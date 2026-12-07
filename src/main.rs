use anyhow::{Context, Result};
use color_name::css::Color;
use std::ptr;
use std::io::{self, Write};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::shm::{ConnectionExt as ShmConnectionExt, Seg as ShmSeg};
use x11rb::protocol::xproto::{ImageFormat, Window};
use std::time::Duration;
use serde::{Serialize, Deserialize};
use std::fs;
use tokio::sync::watch;
use tokio::time::{MissedTickBehavior, interval, sleep};

use x11rb::protocol::randr::ConnectionExt as RandrConnectionExt;

use crate::color::ColorHackTrait;
use crate::home_assistant::HomeAssistant;
use crate::palette::{ColorStats, extract_palette};
use crate::scene::{FrameChange, SceneDetector};

mod color;
mod home_assistant;
mod palette;
mod scene;

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct AppConfig {
    home_assistant_url: String,
    light_entities: Vec<String>,
    monitor_index: Option<usize>,
}

const CAPTURE_INTERVAL: Duration = Duration::from_millis(150);
const LIGHT_RETRY_INTERVAL: Duration = Duration::from_secs(1);

struct CaptureGeometry {
    root: Window,
    x: i16,
    y: i16,
    width: u16,
    height: u16,
}

#[tokio::main]
async fn main() -> Result<()> {
    // 1. Config & X11 Setup (Early Init)
    let (conn, screen_num) = x11rb::connect(None).context("Failed to connect to X11")?;
    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;
    let _depth = screen.root_depth;
    
    // Check for existing config
    let config_path = "config.json";
    let mut config: AppConfig = match fs::read_to_string(config_path) {
        Ok(content) => serde_json::from_str(&content).context("Invalid config.json")?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => AppConfig::default(),
        Err(error) => return Err(error).context("Could not read config.json"),
    };
    let mut config_changed = false;
    
    // 2. Monitor Selection (if needed)
    // Gather monitors
    let mut crtcs = Vec::new();
    if conn.extension_information(x11rb::protocol::randr::X11_EXTENSION_NAME)?.is_some() {
         let resources = conn.randr_get_screen_resources(root)?.reply()?;
         for &crtc in &resources.crtcs {
             if let Ok(info) = conn.randr_get_crtc_info(crtc, 0)?.reply()
                 && info.width > 0 && info.height > 0 {
                     crtcs.push(info);
                 }
         }
         // Sort left-to-right, top-to-bottom
         crtcs.sort_by(|a, b| {
             if a.x != b.x { a.x.cmp(&b.x) } else { a.y.cmp(&b.y) }
         });
    }

    if config.monitor_index.is_none() && !crtcs.is_empty() {
        println!("Multiple monitors detected:");
        println!("  All: Capture entire desktop (Enter)");
        for (i, c) in crtcs.iter().enumerate() {
            println!("  {}: {}x{} at {},{}", i, c.width, c.height, c.x, c.y);
        }
        
        let input = prompt(&format!("Select Monitor [0-{}]: ", crtcs.len() - 1))?;
        
        if !input.is_empty() {
             if let Ok(idx) = input.parse::<usize>() {
                 if idx < crtcs.len() {
                     config.monitor_index = Some(idx);
                     config_changed = true;
                 } else {
                     println!("Invalid index, defaulting to All.");
                 }
             } else {
                  println!("Invalid input, defaulting to All.");
             }
        }
    }

    // Determine geometry
    let mut width = screen.width_in_pixels;
    let mut height = screen.height_in_pixels;
    let mut x_offset = 0i16;
    let mut y_offset = 0i16;

    if let Some(idx) = config.monitor_index {
        if let Some(target) = crtcs.get(idx) {
             println!("Selected Monitor {}: {}x{} at {},{}", idx, target.width, target.height, target.x, target.y);
             width = target.width;
             height = target.height;
             x_offset = target.x;
             y_offset = target.y;
        } else {
             println!("Monitor index {} out of range, using full screen.", idx);
        }
    } else {
        println!("Using full screen: {}x{}", width, height);
    }

    if conn
        .extension_information(x11rb::protocol::shm::X11_EXTENSION_NAME)?
        .is_none()
    {
        anyhow::bail!("X11 SHM extension not available");
    }

    let size = (width as usize) * (height as usize) * 4;
    let (_shm_id, shm_ptr, shm_seg) = setup_shm(&conn, size)?;

    let token = std::env::var("HA_TOKEN")
        .context("Set HA_TOKEN to a Home Assistant long-lived access token before running")?;
    if config.home_assistant_url.is_empty() {
        config.home_assistant_url = prompt("Home Assistant URL (including http:// or https://): ")?;
        config_changed = true;
    }
    let home_assistant = HomeAssistant::new(&config.home_assistant_url, &token)?;
    let lights = home_assistant.color_lights().await?;
    anyhow::ensure!(!lights.is_empty(), "No color-capable lights found in Home Assistant");
    if config.light_entities.is_empty() {
        println!("Color-capable Home Assistant lights:");
        for light in &lights {
            println!("  {} ({})", light.entity_id, light.name());
        }
        config.light_entities = prompt("Enter light entity IDs separated by commas: ")?
            .split(',')
            .map(|id| id.trim().to_owned())
            .collect();
        config_changed = true;
    }
    for (index, id) in config.light_entities.iter().enumerate() {
        anyhow::ensure!(
            lights.iter().any(|light| &light.entity_id == id),
            "{id:?} is not a color-capable Home Assistant light; check light_entities in config.json"
        );
        anyhow::ensure!(!config.light_entities[..index].contains(id), "Duplicate light entity: {id}");
    }
    if config_changed {
        fs::write(config_path, serde_json::to_string_pretty(&config)?)?;
        println!("Configuration saved to {config_path}");
    }

    println!("Starting sync for {}...", config.light_entities.join(", "));
    let (scene_palette, updates) = watch::channel(Vec::new());
    for (index, id) in config.light_entities.into_iter().enumerate() {
        tokio::spawn(sync_light(
            home_assistant.clone(),
            id,
            index,
            updates.clone(),
        ));
    }

    let geometry = CaptureGeometry {
        root,
        x: x_offset,
        y: y_offset,
        width,
        height,
    };
    let mut detector = SceneDetector::default();
    let mut capture_clock = interval(CAPTURE_INTERVAL);
    capture_clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        capture_clock.tick().await;
        match capture_and_process(&conn, shm_seg, shm_ptr, &geometry, &mut detector) {
            Ok(Some(palette)) => {
                scene_palette.send_replace(palette);
            }
            Ok(None) => {}
            Err(error) => eprintln!("Capture failed: {error:#}"),
        }
    }
}

fn prompt(message: &str) -> Result<String> {
    print!("{message}");
    io::stdout().flush()?;
    let mut input = String::new();
    anyhow::ensure!(io::stdin().read_line(&mut input)? != 0, "Input closed during setup");
    Ok(input.trim().to_owned())
}

async fn sync_light(
    home_assistant: HomeAssistant,
    id: String,
    index: usize,
    mut updates: watch::Receiver<Vec<ColorStats>>,
) {
    let mut delivered = None;
    loop {
        let next = {
            let palette = updates.borrow_and_update();
            palette
                .iter()
                .cycle()
                .nth(index)
                .map(|color| (color.r, color.g, color.b))
        };
        if let Some(rgb) = next && delivered != Some(rgb) {
            match home_assistant.set_light(&id, rgb).await {
                Ok(()) => {
                    delivered = Some(rgb);
                    // A more recent scene may already be available.
                    continue;
                }
                Err(error) => eprintln!("Error updating light {id}: {error:#}"),
            }
            delivered = None;
            tokio::select! {
                _ = sleep(LIGHT_RETRY_INTERVAL) => {},
                changed = updates.changed() => if changed.is_err() { break; },
            }
            continue;
        }
        if updates.changed().await.is_err() {
            break;
        }
    }
}

fn capture_and_process(
    conn: &impl Connection,
    shm_seg: ShmSeg,
    shm_ptr: *const u8,
    geo: &CaptureGeometry,
    detector: &mut SceneDetector,
) -> Result<Option<Vec<ColorStats>>> {
    let cookie = conn.shm_get_image(
        geo.root,
        geo.x,
        geo.y,
        geo.width,
        geo.height,
        !0, 
        ImageFormat::Z_PIXMAP.into(),
        shm_seg,
        0,
    )?;
    
    let reply = cookie.reply().context("Failed to get image")?;
    
    let len = (geo.width as usize) * (geo.height as usize) * 4;
    anyhow::ensure!(reply.size as usize == len, "Expected a 32-bit X11 image");
    let data = unsafe { std::slice::from_raw_parts(shm_ptr, len) };
    let width = usize::from(geo.width);
    let height = usize::from(geo.height);
    // Live capture has no complete timeline to rank, so use a fixed cutoff.
    const LIVE_CUT_THRESHOLD: f32 = 27.0;
    match detector.update(data, width, height) {
        Some(FrameChange::Initial) => println!("--- Initial scene palette ---"),
        Some(FrameChange::Compared { score }) if score >= LIVE_CUT_THRESHOLD => {
            println!("--- Scene cut (score: {score:.1}) ---");
        }
        _ => return Ok(None),
    }

    let stats = extract_palette(data, width, height);
    for (i, stat) in stats.iter().take(5).enumerate() {
        let name = Color::similar_static([stat.r, stat.g, stat.b]);
        
        println!(
            "#{}: RGB({}, {}, {}) ({}) | Samples: {} | Score: {:.3}",
            i + 1, stat.r, stat.g, stat.b, name, stat.count, stat.score
        );
    }
    
    println!("---------------------------");
    
    Ok((!stats.is_empty()).then_some(stats))
}

fn setup_shm(
    conn: &impl Connection,
    size: usize,
) -> Result<(i32, *mut u8, ShmSeg)> {
    let shm_id = unsafe {
        libc::shmget(
            libc::IPC_PRIVATE,
            size,
            libc::IPC_CREAT | 0o777,
        )
    };
    if shm_id == -1 {
        anyhow::bail!("Failed to shmget");
    }

    let shm_ptr = unsafe { libc::shmat(shm_id, ptr::null(), 0) };
    if (shm_ptr as isize) == -1 {
        unsafe { libc::shmctl(shm_id, libc::IPC_RMID, ptr::null_mut()) };
        anyhow::bail!("Failed to shmat");
    }

    let shm_seg = conn.generate_id()?;
    conn.shm_attach(shm_seg, shm_id as u32, false)?;
    unsafe { libc::shmctl(shm_id, libc::IPC_RMID, ptr::null_mut()) };

    Ok((shm_id, shm_ptr as *mut u8, shm_seg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_monitor_when_migrating_legacy_config() {
        let config: AppConfig = serde_json::from_str(
            r#"{"ip":"192.0.2.1","username":"test-user","monitor_index":1,"stability_bonus":2.0}"#,
        )
        .unwrap();
        assert!(config.home_assistant_url.is_empty());
        assert!(config.light_entities.is_empty());
        assert_eq!(config.monitor_index, Some(1));
    }
}

