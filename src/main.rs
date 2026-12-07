use anyhow::{Context, Result};
use color_name::css::Color;
use std::ptr;
use std::io::{self, Write};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::shm::{ConnectionExt as ShmConnectionExt, Seg as ShmSeg};
use x11rb::protocol::xproto::{ImageFormat, Window};
use std::sync::Arc;
use std::time::Duration;
use hueclient::{Bridge, CommandLight};
use serde::{Serialize, Deserialize};
use std::fs;
use tokio::sync::watch;
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};

use x11rb::protocol::randr::ConnectionExt as RandrConnectionExt;

use crate::color::ColorHackTrait;
use crate::palette::{ColorStats, extract_palette};
use crate::scene::{SceneChange, SceneDetector};

mod color;
mod palette;
mod scene;

#[derive(Default, Serialize, Deserialize)]
struct AppConfig {
    ip: String,
    username: String,
    monitor_index: Option<usize>,
}

const CAPTURE_INTERVAL: Duration = Duration::from_millis(150);
const HUE_RETRY_INTERVAL: Duration = Duration::from_secs(1);
const HUE_REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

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
    let mut config: AppConfig = fs::read_to_string(config_path)
        .ok()
        .and_then(|content| serde_json::from_str(&content).ok())
        .unwrap_or_default();
    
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
        
        print!("Select Monitor [0-{}]: ", crtcs.len() - 1);
        io::stdout().flush()?;
        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        let input = input.trim();
        
        if !input.is_empty() {
             if let Ok(idx) = input.parse::<usize>() {
                 if idx < crtcs.len() {
                     config.monitor_index = Some(idx);
                     // Save immediately (if we have other fields, or partial save?)
                     // If IP/User are empty, we might be saving partial config, which is fine.
                     // But wait, if we only have monitor_index, we might lose IP/username if we parsed a default.
                     // The logic above loads valid config or empty.
                     // If config was loaded, parsing failures fallback to empty. 
                     // Assuming config file is valid json or doesn't exist.
                     
                     // We should try to save if we have at least partial data.
                     let json = serde_json::to_string_pretty(&config)?;
                     fs::write(config_path, json)?;
                     println!("Monitor preferences saved.");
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

    // 3. Hue Setup
    let mut auth_bridge: Option<Arc<Bridge>> = None;
    
    // Try stored config
    if !config.ip.is_empty() && !config.username.is_empty()
         && let Ok(ip_parts) = parse_ip(&config.ip) {
             let bridge = Bridge::for_ip(ip_parts).with_user(&config.username);
             // Verify
             match bridge.get_all_lights().await {
                 Ok(_) => {
                     println!("Connected to Hue Bridge at {}", config.ip);
                     auth_bridge = Some(Arc::new(bridge));
                 },
                 Err(e) => println!("Stored connection failed: {:?}", e),
             }
         }

    if auth_bridge.is_none() {
        print!("Enter Hue Bridge IP: ");
        io::stdout().flush()?;
        let mut ip_str = String::new();
        io::stdin().read_line(&mut ip_str)?;
        let ip_str = ip_str.trim().to_string();
        
        let ip_array = parse_ip(&ip_str).context("Invalid IP address")?;
        let bridge = Bridge::for_ip(ip_array);
        
        println!("Please press the link button on the Hue Bridge, then press Enter here.");
        let mut _input = String::new();
        io::stdin().read_line(&mut _input)?;
        
        println!("Registering...");
        let registered = bridge.register_application("hue-sync-linux").await
            .map_err(|e| anyhow::anyhow!("Failed to register: {:?}", e))?;
            
        let username = registered.application_key.clone();
        println!("Registered successfully! Key: {}", username);
        
        // Update & Save Config
        config.ip = ip_str;
        config.username = username;
        let json = serde_json::to_string_pretty(&config)?;
        fs::write(config_path, json)?;
        println!("Configuration saved to {}", config_path);
        
        auth_bridge = Some(Arc::new(registered));
    }
    
    let auth_bridge = auth_bridge.unwrap(); 
        
    println!("Finding lights...");
    let lights = auth_bridge.get_all_lights().await
        .map_err(|e| anyhow::anyhow!("Failed to get lights: {:?}", e))?;
        
    println!("Found {} lights. Starting sync...", lights.len());
    let (scene_palette, updates) = watch::channel(Vec::new());
    for (index, light) in lights.into_iter().enumerate() {
        tokio::spawn(sync_light(
            auth_bridge.clone(),
            light.id,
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

async fn sync_light(
    bridge: Arc<Bridge>,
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
            let command = light_command(rgb);
            match timeout(HUE_REQUEST_TIMEOUT, bridge.set_light_state(&id, &command)).await {
                Ok(Ok(())) => {
                    delivered = Some(rgb);
                    // A more recent scene may already be available.
                    continue;
                }
                Ok(Err(error)) => eprintln!("Error updating light {id}: {error:?}"),
                Err(_) => eprintln!("Timed out updating light {id}"),
            }
            delivered = None;
            tokio::select! {
                _ = sleep(HUE_RETRY_INTERVAL) => {},
                changed = updates.changed() => if changed.is_err() { break; },
            }
            continue;
        }
        if updates.changed().await.is_err() {
            break;
        }
    }
}

fn light_command((r, g, b): (u8, u8, u8)) -> CommandLight {
    let command = CommandLight::default().with_transition_time(0);
    let brightest = r.max(g).max(b);
    if brightest == 0 {
        return command.off();
    }
    let (x, y) = rgb_to_xy(r, g, b);
    command
        .on()
        .with_brightness(f32::from(brightest) / 255.0 * 100.0)
        .with_xy(x, y)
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
    let Some(change) = detector.update(data, width, height) else {
        return Ok(None);
    };
    match change {
        SceneChange::Initial => println!("--- Initial scene palette ---"),
        SceneChange::Cut { score } => println!("--- Scene cut (score: {score:.1}) ---"),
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

#[allow(non_snake_case)]
fn rgb_to_xy(r: u8, g: u8, b: u8) -> (f32, f32) {
    let r = r as f32 / 255.0;
    let g = g as f32 / 255.0;
    let b = b as f32 / 255.0;

    let r = if r > 0.04045 { ((r + 0.055) / 1.055).powf(2.4) } else { r / 12.92 };
    let g = if g > 0.04045 { ((g + 0.055) / 1.055).powf(2.4) } else { g / 12.92 };
    let b = if b > 0.04045 { ((b + 0.055) / 1.055).powf(2.4) } else { b / 12.92 };

    let x = r * 0.4124564 + g * 0.3575761 + b * 0.1804375;
    let y = r * 0.2126729 + g * 0.7151522 + b * 0.0721750;
    let z = r * 0.0193339 + g * 0.119_192 + b * 0.9503041;
    
    let sum = x + y + z;
    if sum == 0.0 {
        return (0.3127, 0.3290);
    }

    (x / sum, y / sum)
}

fn parse_ip(ip_str: &str) -> Result<[u8; 4]> {
    let parts: Vec<u8> = ip_str.split('.')
        .map(|s| s.parse().unwrap_or(0))
        .collect();
    if parts.len() != 4 {
        anyhow::bail!("Invalid IP format");
    }
    Ok([parts[0], parts[1], parts[2], parts[3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_bridge_and_monitor_from_legacy_config() {
        let config: AppConfig = serde_json::from_str(
            r#"{"ip":"192.0.2.1","username":"test-user","monitor_index":1,"stability_bonus":2.0}"#,
        )
        .unwrap();
        assert_eq!(config.ip, "192.0.2.1");
        assert_eq!(config.username, "test-user");
        assert_eq!(config.monitor_index, Some(1));
    }

    #[test]
    fn switches_off_for_black_and_sends_color_for_a_visible_palette() {
        let off = serde_json::to_value(light_command((0, 0, 0))).unwrap();
        assert_eq!(off["on"]["on"], false);
        assert_eq!(off["dynamics"]["duration"], 0);
        assert!(off.get("dimming").is_none());

        let red = serde_json::to_value(light_command((255, 0, 0))).unwrap();
        assert_eq!(red["on"]["on"], true);
        assert_eq!(red["dimming"]["brightness"], 100.0);
        assert_eq!(red["dynamics"]["duration"], 0);
        assert!(red["color"]["xy"]["x"].as_f64().unwrap() > 0.6);
    }
}

