use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet};
use std::ptr;
use std::io::{self, Write};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::shm::{ConnectionExt as ShmConnectionExt, Seg as ShmSeg};
use x11rb::protocol::xproto::{ImageFormat, Window};
use std::sync::Arc;
use hueclient::{Bridge, CommandLight, CommandLightColor, CommandLightDimming, XY};
// If hueclient::Bridge is top level, I will adjust. User said hueclient::Bridge::for_ip.



use serde::{Serialize, Deserialize};
use std::fs;

use x11rb::protocol::randr::ConnectionExt as RandrConnectionExt;

#[derive(Serialize, Deserialize)]
struct AppConfig {
    ip: String,
    username: String,
    monitor_index: Option<usize>,
    #[serde(default = "default_stability")]
    stability_bonus: f32,
}

fn default_stability() -> f32 { 1.0 }

#[derive(Debug, Clone, Copy)]
struct ColorStats {
    h: u16,   // 0-360
    s: u8,    // 0-100
    v: u8,    // 0-100
    count: u32,
    weight: f32,
    final_score: f32,
}

#[tokio::main]
async fn main() -> Result<()> {
    // 1. Config & X11 Setup (Early Init)
    let (conn, screen_num) = x11rb::connect(None).context("Failed to connect to X11")?;
    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;
    let depth = screen.root_depth;
    
    // Check for existing config
    let config_path = "config.json";
    let mut config: AppConfig = if let Ok(content) = fs::read_to_string(config_path) {
        serde_json::from_str(&content).unwrap_or(AppConfig { ip: String::new(), username: String::new(), monitor_index: None, stability_bonus: 1.0 })
    } else {
        AppConfig { ip: String::new(), username: String::new(), monitor_index: None, stability_bonus: 1.0 }
    };
    
    // 2. Monitor Selection (if needed)
    // Gather monitors
    let mut crtcs = Vec::new();
    if conn.extension_information(x11rb::protocol::randr::X11_EXTENSION_NAME)?.is_some() {
         let resources = conn.randr_get_screen_resources(root)?.reply()?;
         for &crtc in &resources.crtcs {
             if let Ok(info) = conn.randr_get_crtc_info(crtc, 0)?.reply() {
                 if info.width > 0 && info.height > 0 {
                     crtcs.push(info);
                 }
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
    if !config.ip.is_empty() && !config.username.is_empty() {
         if let Ok(ip_parts) = parse_ip(&config.ip) {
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
    let light_ids: Vec<String> = lights.into_iter().map(|l| l.id).collect();

    println!("SHM initialized. Starting capture loop...");

    let mut last_light_colors: Vec<Option<(u16, u8, u8)>> = vec![None; light_ids.len()];

    // Loop
    loop {
        // Create list of previously active colors for stability bonus
        let previous_colors: Vec<(u16, u8, u8)> = last_light_colors.iter().filter_map(|&c| c).collect();

        // Capture frame
        let palette = capture_and_process(
            &conn, shm_seg, shm_ptr, root, x_offset, y_offset, width, height, depth, 
            &previous_colors, config.stability_bonus
        )?;
        
        if palette.is_empty() {
             tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
             continue;
        }

        // Only consider top N candidates for assignment to avoid sticking to noise
        let palette: Vec<ColorStats> = palette.into_iter().take(8).collect();

        // 1. Prepare candidates (Top N, where N = number of lights)
        // Ensure we have exactly enough candidates (cycle if needed)
        let mut candidates: Vec<ColorStats> = palette.iter().take(light_ids.len()).cloned().collect();
        if !palette.is_empty() && candidates.len() < light_ids.len() {
             let mut i = 0;
             while candidates.len() < light_ids.len() {
                 candidates.push(palette[i % palette.len()].clone());
                 i += 1;
             }
        }

        // 2. Calculate Costs (Edges)
        struct Edge { light_idx: usize, cand_idx: usize, dist: i32 }
        let mut edges = Vec::with_capacity(light_ids.len() * candidates.len());

        for (l_idx, prev_color) in last_light_colors.iter().enumerate() {
            for (c_idx, cand) in candidates.iter().enumerate() {
                let dist = if let Some(prev) = prev_color {
                    color_dist(*prev, (cand.h, cand.s, cand.v))
                } else {
                     // No history = low priority
                     i32::MAX 
                };
                edges.push(Edge { light_idx: l_idx, cand_idx: c_idx, dist });
            }
        }

        // 3. Greedy Match
        edges.sort_by_key(|e| e.dist);

        let mut new_assignments = vec![None; light_ids.len()];
        let mut used_candidates = vec![false; candidates.len()];
        let mut assigned_lights = vec![false; light_ids.len()];

        for edge in edges {
            if !assigned_lights[edge.light_idx] && !used_candidates[edge.cand_idx] {
                new_assignments[edge.light_idx] = Some(candidates[edge.cand_idx]);
                assigned_lights[edge.light_idx] = true;
                used_candidates[edge.cand_idx] = true;
            }
        }
        
        // Safety fallback (assign any unused to any unassigned)
        // Should rarely be needed if candidates.len() >= lights.len()
        for i in 0..light_ids.len() {
            if new_assignments[i].is_none() {
                 if let Some(c_idx) = used_candidates.iter().position(|&used| !used) {
                     new_assignments[i] = Some(candidates[c_idx]);
                     used_candidates[c_idx] = true;
                 } else {
                     // Truly desperation, just reuse first candidate
                      if let Some(first) = candidates.first() {
                           new_assignments[i] = Some(*first);
                      }
                 }
            }
        }

        for (i, light_id) in light_ids.iter().enumerate() {
            if let Some(color) = new_assignments[i] {
                let curr_val = (color.h, color.s, color.v);
                
                // Check if THIS specific light needs an update
                if last_light_colors[i] == Some(curr_val) {
                     continue;
                }
                last_light_colors[i] = Some(curr_val);
    
                // Update lights
                // Hue API:
                // hue: 0 - 65535 (our h is 0-360)
                // sat: 0 - 254   (our s is 0-100)
                // bri: 0 - 254   (our v is 0-100)
                
                let _hue_val = ((color.h as u32 * 65535) / 360) as u16;
                let _sat_val = ((color.s as u32 * 254) / 100) as u8;
                let bri_val = color.v as f32;
                
                let (r, g, b) = hsv_to_rgb(color.h, color.s, color.v);
                let (x, y) = rgb_to_xy(r, g, b);
                    
                let cmd = CommandLight {
                    on: Some(hueclient::On { on: true }), 
                    dimming: Some(CommandLightDimming {
                        brightness: bri_val as f32, 
                    }),
                    color: Some(CommandLightColor {
                        xy: XY { x, y },
                    }),
                    dynamics: None,
                    color_temperature: None,
                };
                
                let bridge = auth_bridge.clone();
                let id = light_id.clone();
                
                tokio::spawn(async move {
                    let e = bridge.set_light_state(&id, &cmd).await;
                    if let Err(e) = e {
                         // println!("Failed to set light state: {:?}", e);
                    }
                });
            }
        }
        
        // Wait ~50ms to throttle
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
    }
}

// ... setup_shm ... (same as before)

// ... capture_and_process ...
// Modified to return Option<ColorStats>
fn capture_and_process(
    conn: &impl Connection,
    shm_seg: ShmSeg,
    shm_ptr: *const u8,
    root: Window,
    x: i16,
    y: i16,
    width: u16,
    height: u16,
    _depth: u8,
    previous_colors: &[(u16, u8, u8)],
    stability_bonus: f32,
) -> Result<Vec<ColorStats>> {
    let cookie = conn.shm_get_image(
        root,
        x,
        y,
        width,
        height,
        !0, 
        ImageFormat::Z_PIXMAP.into(),
        shm_seg,
        0,
    )?;
    
    let _reply = cookie.reply().context("Failed to get image")?;
    
    let len = (width as usize) * (height as usize) * 4;
    let data = unsafe { std::slice::from_raw_parts(shm_ptr, len) };
    
    let stats = analyze_colors(data, previous_colors, stability_bonus);
    
    println!("--- Frame Palette (HSV) ---");
    // ... printing logic ...
    for (i, stat) in stats.iter().take(5).enumerate() {
        let (r, g, b) = hsv_to_rgb(stat.h, stat.s, stat.v);
        let name = color_name::css::Color::similar([r, g, b]);
        
        println!(
            "#{}: HSV({:3}, {:3}%, {:3}%) ({}) | W: {:.2} | Score: {:.0}",
            i + 1, stat.h, stat.s, stat.v, name, stat.weight, stat.final_score
        );
    }
    
    println!("---------------------------");
    
    // Return all discovered stats (candidates) for multi-light assignment
    Ok(stats)
}

// ... analyze_colors, rgb_to_hsv, hsv_to_rgb, calculate_weight ... (same as before)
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

fn analyze_colors(data: &[u8], previous_colors: &[(u16, u8, u8)], bonus: f32) -> Vec<ColorStats> {
    let mut cluster_counts: HashMap<(u16, u8, u8), u32> = HashMap::new();
    
    let h_step = 15; 
    let s_step = 5;  
    let v_step = 5;  

    let step_pixels = 10;
    let stride = 4 * step_pixels;
    
    for chunk in data.chunks_exact(stride) {
        if chunk.len() >= 3 {
             let b = chunk[0];
             let g = chunk[1];
             let r = chunk[2];
             
             let (h, s, v) = rgb_to_hsv(r, g, b);
             
             let qh = (h / h_step) * h_step;
             let qs = (s / s_step) * s_step;
             let qv = (v / v_step) * v_step;
             
             *cluster_counts.entry((qh, qs, qv)).or_insert(0) += 1;
        }
    }
    
    let mut candidates: Vec<ColorStats> = cluster_counts
        .into_iter()
        .map(|((h, s, v), count)| {
            let mut weight = calculate_weight(h, s, v);
            
            // Apply stability bonus if this color was present previously
            if previous_colors.iter().any(|&(ph, ps, pv)| ph == h && ps == s && pv == v) {
                weight += bonus;
            }

            ColorStats {
                h, s, v,
                count,
                weight,
                final_score: (count as f32) * weight,
            }
        })
        .collect();
        
    candidates.sort_by(|a, b| b.final_score.partial_cmp(&a.final_score).unwrap_or(std::cmp::Ordering::Equal));
    
    candidates
}

fn color_dist(c1: (u16, u8, u8), c2: (u16, u8, u8)) -> i32 {
    let (h1, s1, v1) = c1;
    let (h2, s2, v2) = c2;
    
    let h_diff = (h1 as i32 - h2 as i32).abs();
    let h_diff = if h_diff > 180 { 360 - h_diff } else { h_diff };
    
    let s_diff = (s1 as i32 - s2 as i32).abs();
    let v_diff = (v1 as i32 - v2 as i32).abs();
    
    // Weight hue higher? 
    // H: 0-180, S: 0-100, V: 0-100.
    // Scales are comparable.
    h_diff * h_diff + s_diff * s_diff + v_diff * v_diff
}


fn rgb_to_hsv(r: u8, g: u8, b: u8) -> (u16, u8, u8) {
    let r_f = r as f32 / 255.0;
    let g_f = g as f32 / 255.0;
    let b_f = b as f32 / 255.0;

    let max = r_f.max(g_f).max(b_f);
    let min = r_f.min(g_f).min(b_f);
    let delta = max - min;

    let h_f = if delta == 0.0 {
        0.0
    } else if max == r_f {
        60.0 * ((g_f - b_f) / delta % 6.0)
    } else if max == g_f {
        60.0 * ((b_f - r_f) / delta + 2.0)
    } else {
        60.0 * ((r_f - g_f) / delta + 4.0)
    };

    let s_f = if max == 0.0 { 0.0 } else { delta / max };
    
    let h = if h_f < 0.0 { h_f + 360.0 } else { h_f };
    
    (
        (h.round() as u16) % 360,
        (s_f * 100.0).round() as u8,
        (max * 100.0).round() as u8
    )
}

fn hsv_to_rgb(h: u16, s: u8, v: u8) -> (u8, u8, u8) {
    let s_f = s as f32 / 100.0;
    let v_f = v as f32 / 100.0;
    let c = v_f * s_f;
    let h_prime = h as f32 / 60.0;
    let x = c * (1.0 - (h_prime % 2.0 - 1.0).abs());
    let m = v_f - c;

    let (r1, g1, b1) = if h_prime < 1.0 { (c, x, 0.0) }
    else if h_prime < 2.0 { (x, c, 0.0) }
    else if h_prime < 3.0 { (0.0, c, x) }
    else if h_prime < 4.0 { (0.0, x, c) }
    else if h_prime < 5.0 { (x, 0.0, c) }
    else { (c, 0.0, x) };

    (
        ((r1 + m) * 255.0).round() as u8,
        ((g1 + m) * 255.0).round() as u8,
        ((b1 + m) * 255.0).round() as u8
    )
}

fn calculate_weight(_h: u16, s: u8, v: u8) -> f32 {
    let s_norm = s as f32 / 100.0;
    let v_norm = v as f32 / 100.0;
    
    // Penalize darkness hard
    if v < 20 { 
        return 0.05; 
    }
    
    // Penalize grayness hard
    if s < 10 { 
        return 0.05; 
    }
    
    // Quadratic curve for saturation (rewards high saturation increasingly)
    // Linear curve for brightness
    let score = s_norm.powf(2.0) * v_norm;
    
    // Base weight 1.0 + bonus up to 20.0
    1.0 + (score * 20.0)
}

fn rgb_to_xy(r: u8, g: u8, b: u8) -> (f32, f32) {
    let r = r as f32 / 255.0;
    let g = g as f32 / 255.0;
    let b = b as f32 / 255.0;

    let r = if r > 0.04045 { ((r + 0.055) / 1.055).powf(2.4) } else { r / 12.92 };
    let g = if g > 0.04045 { ((g + 0.055) / 1.055).powf(2.4) } else { g / 12.92 };
    let b = if b > 0.04045 { ((b + 0.055) / 1.055).powf(2.4) } else { b / 12.92 };

    // Standard sRGB D65 Matrix
    let x = r * 0.4124564 + g * 0.3575761 + b * 0.1804375;
    let y = r * 0.2126729 + g * 0.7151522 + b * 0.0721750;
    let z = r * 0.0193339 + g * 0.1191920 + b * 0.9503041;

    // Standard Wide RGB D65 conversion
    let x_final = x / (x + y + z);
    let y_final = y / (x + y + z);
    
    if x_final.is_nan() { (0.0, 0.0) } else { (x_final, y_final) }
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
