use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet};
use std::ptr;
use std::io::{self, Write};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::shm::{ConnectionExt as ShmConnectionExt, Seg as ShmSeg};
use x11rb::protocol::xproto::{ImageFormat, Window};
use std::sync::Arc;
use hueclient::{Bridge, CommandLight};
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
    l: f32,
    a: f32,
    b: f32,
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

    let mut last_light_colors: Vec<Option<(f32, f32, f32)>> = vec![None; light_ids.len()];

    // Loop
    loop {
        // Create list of previously active colors for stability bonus
        let previous_colors: Vec<(f32, f32, f32)> = last_light_colors.iter().filter_map(|&c| c).collect();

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
        struct Edge { light_idx: usize, cand_idx: usize, dist: f32 }
        let mut edges = Vec::with_capacity(light_ids.len() * candidates.len());

        for (l_idx, prev_color) in last_light_colors.iter().enumerate() {
            for (c_idx, cand) in candidates.iter().enumerate() {
                let dist = if let Some(prev) = prev_color {
                    color_dist(*prev, (cand.l, cand.a, cand.b))
                } else {
                     // No history = low priority
                     f32::MAX 
                };
                edges.push(Edge { light_idx: l_idx, cand_idx: c_idx, dist });
            }
        }

        // 3. Greedy Match
        edges.sort_by(|a, b| a.dist.partial_cmp(&b.dist).unwrap_or(std::cmp::Ordering::Equal));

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
        for i in 0..light_ids.len() {
            if new_assignments[i].is_none() {
                 if let Some(c_idx) = used_candidates.iter().position(|&used| !used) {
                     new_assignments[i] = Some(candidates[c_idx]);
                     used_candidates[c_idx] = true;
                 } else {
                     // Reuse first candidate
                      if let Some(first) = candidates.first() {
                           new_assignments[i] = Some(*first);
                      }
                 }
            }
        }

        for (i, light_id) in light_ids.iter().enumerate() {
            if let Some(color) = new_assignments[i] {
                let curr_val = (color.l, color.a, color.b);
                
                // Compare with last state
                if let Some(last) = last_light_colors[i] {
                    // Check if change is significant enough to send update (Delta E ~ 5.0)
                    if color_dist(last, curr_val) < 5.0 {
                         continue;
                    }
                }
                last_light_colors[i] = Some(curr_val);
    
                // Convert LAB to XYZ then to xy for Hue
                let (x_val, y_val, z_val) = lab_to_xyz(color.l, color.a, color.b);
                let sum = x_val + y_val + z_val;
                let (x, y) = if sum == 0.0 {
                     (0.3127, 0.3290)
                } else {
                     (x_val / sum, y_val / sum)
                };

                // Brightness: L (0-100) -> 0-100 for this API/Bridge version
                let bri_val = color.l.clamp(0.0, 100.0);
                    
                let cmd = CommandLight::default()
                    .on()
                    .with_brightness(bri_val)
                    .with_xy(x, y)
                    .with_transition_time(1); // 1 = 100ms
                
                let bridge = auth_bridge.clone();
                let id = light_id.clone();
                
                let i_copy = i; 
                tokio::spawn(async move {
                    match bridge.set_light_state(&id, &cmd).await {
                        Ok(_) => {
                             println!("Sent to #{}: xy({:.3}, {:.3}) bri({})", i_copy, x, y, bri_val);
                        },
                        Err(e) => {
                             eprintln!("Error sending to #{}: {:?}", i_copy, e);
                        }
                    }
                });
            }
        }
        
        // Wait ~150ms to throttle (Hue Bridge limit is ~10-20 cmds/sec total, safe is ~5-10)
        tokio::time::sleep(tokio::time::Duration::from_millis(150)).await;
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
    previous_colors: &[(f32, f32, f32)],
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
    
    println!("--- Frame Palette (LAB) ---");
    for (i, stat) in stats.iter().take(5).enumerate() {
        let (r, g, b) = lab_to_rgb(stat.l, stat.a, stat.b);
        let name = color_name::css::Color::similar([r, g, b]);
        
        println!(
            "#{}: LAB({:.1}, {:.1}, {:.1}) ({}) | W: {:.2} | Score: {:.0}",
            i + 1, stat.l, stat.a, stat.b, name, stat.weight, stat.final_score
        );
    }
    
    println!("---------------------------");
    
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

fn analyze_colors(data: &[u8], previous_colors: &[(f32, f32, f32)], bonus: f32) -> Vec<ColorStats> {
    let mut cluster_counts: HashMap<(i32, i32, i32), u32> = HashMap::new();
    
    let l_step = 10.0; 
    let a_step = 10.0;  
    let b_step = 10.0;  

    let step_pixels = 10;
    let stride = 4 * step_pixels;
    
    for chunk in data.chunks_exact(stride) {
        if chunk.len() >= 3 {
             let b = chunk[0];
             let g = chunk[1];
             let r = chunk[2];
             
             let (l, a_val, b_val) = rgb_to_lab(r, g, b);
             
             let ql = (l / l_step).round() as i32;
             let qa = (a_val / a_step).round() as i32;
             let qb = (b_val / b_step).round() as i32;
             
             *cluster_counts.entry((ql, qa, qb)).or_insert(0) += 1;
        }
    }
    
    let mut candidates: Vec<ColorStats> = cluster_counts
        .into_iter()
        .map(|((ql, qa, qb), count)| {
            let l = ql as f32 * l_step;
            let a = qa as f32 * a_step;
            let b = qb as f32 * b_step;

            let mut weight = calculate_weight(l, a, b);
            
            // Apply stability bonus if this color was present previously
            // Only strictly valid colors get the bonus
            if weight > 0.1 {
                if previous_colors.iter().any(|&prev| color_dist(prev, (l, a, b)) < 10.0) {
                    weight += bonus;
                }
            }

            ColorStats {
                l, a, b,
                count,
                weight,
                final_score: (count as f32) * weight,
            }
        })
        .collect();
        
    candidates.sort_by(|a, b| b.final_score.partial_cmp(&a.final_score).unwrap_or(std::cmp::Ordering::Equal));
    
    // Diversity filter: Remove candidates that are too similar to higher-ranked ones
    let mut distinct_candidates = Vec::new();
    for cand in candidates {
        let is_distinct = distinct_candidates.iter().all(|&existing: &ColorStats| {
            color_dist((cand.l, cand.a, cand.b), (existing.l, existing.a, existing.b)) > 15.0
        });
        
        if is_distinct {
            distinct_candidates.push(cand);
        }
    }
    
    distinct_candidates
}

fn color_dist(c1: (f32, f32, f32), c2: (f32, f32, f32)) -> f32 {
    let (l1, a1, b1) = c1;
    let (l2, a2, b2) = c2;
    ((l1-l2).powi(2) + (a1-a2).powi(2) + (b1-b2).powi(2)).sqrt()
}

fn rgb_to_lab(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let (x, y, z) = rgb_to_xyz(r, g, b);
    xyz_to_lab(x, y, z)
}

fn lab_to_rgb(l: f32, a: f32, b: f32) -> (u8, u8, u8) {
    let (x, y, z) = lab_to_xyz(l, a, b);
    xyz_to_rgb(x, y, z)
}

#[allow(non_snake_case)]
fn rgb_to_xyz(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let r = r as f32 / 255.0;
    let g = g as f32 / 255.0;
    let b = b as f32 / 255.0;

    let r = if r > 0.04045 { ((r + 0.055) / 1.055).powf(2.4) } else { r / 12.92 };
    let g = if g > 0.04045 { ((g + 0.055) / 1.055).powf(2.4) } else { g / 12.92 };
    let b = if b > 0.04045 { ((b + 0.055) / 1.055).powf(2.4) } else { b / 12.92 };

    let x = r * 0.4124564 + g * 0.3575761 + b * 0.1804375;
    let y = r * 0.2126729 + g * 0.7151522 + b * 0.0721750;
    let z = r * 0.0193339 + g * 0.1191920 + b * 0.9503041;
    
    (x, y, z)
}

#[allow(non_snake_case)]
fn xyz_to_rgb(x: f32, y: f32, z: f32) -> (u8, u8, u8) {
    let r = x * 3.2404542 - y * 1.5371385 - z * 0.4985314;
    let g = -x * 0.9692660 + y * 1.8760108 + z * 0.0415560;
    let b = x * 0.0556434 - y * 0.2040259 + z * 1.0572252;
    
    fn gamma(c: f32) -> f32 {
        if c <= 0.0031308 {
            12.92 * c
        } else {
            1.055 * c.powf(1.0/2.4) - 0.055
        }
    }
    
    let r = gamma(r).clamp(0.0, 1.0);
    let g = gamma(g).clamp(0.0, 1.0);
    let b = gamma(b).clamp(0.0, 1.0);
    
    (
        (r * 255.0).round() as u8,
        (g * 255.0).round() as u8,
        (b * 255.0).round() as u8
    )
}

#[allow(non_snake_case)]
fn xyz_to_lab(x: f32, y: f32, z: f32) -> (f32, f32, f32) {
    let xn = 0.95047;
    let yn = 1.00000;
    let zn = 1.08883;

    let fx = lab_f(x / xn);
    let fy = lab_f(y / yn);
    let fz = lab_f(z / zn);

    let l = 116.0 * fy - 16.0;
    let a = 500.0 * (fx - fy);
    let b = 200.0 * (fy - fz);

    (l, a, b)
}

#[allow(non_snake_case)]
fn lab_to_xyz(l: f32, a: f32, b: f32) -> (f32, f32, f32) {
    let xn = 0.95047;
    let yn = 1.00000;
    let zn = 1.08883;
    
    let fy = (l + 16.0) / 116.0;
    let fx = a / 500.0 + fy;
    let fz = fy - b / 200.0;
    
    let x = xn * lab_f_inv(fx);
    let y = yn * lab_f_inv(fy);
    let z = zn * lab_f_inv(fz);
    
    (x, y, z)
}

fn lab_f(t: f32) -> f32 {
    let delta = 6.0 / 29.0;
    if t > delta * delta * delta {
        t.powf(1.0 / 3.0)
    } else {
        (t / (3.0 * delta * delta)) + (4.0 / 29.0)
    }
}

fn lab_f_inv(t: f32) -> f32 {
    let delta = 6.0 / 29.0;
    if t > delta {
        t * t * t
    } else {
        3.0 * delta * delta * (t - 4.0 / 29.0)
    }
}

fn calculate_weight(l: f32, a: f32, b: f32) -> f32 {
    // Penalize very dark
    if l < 10.0 { return 0.0001; }
    
    // Penalize low chroma (gray)
    let chroma = (a*a + b*b).sqrt();
    if chroma < 10.0 { return 0.0001; }
    
    // Favor high chroma, decent lightness
    let c_norm = chroma / 128.0; // Max theoretical chroma is higher but 128 is "saturated"
    let l_norm = l / 100.0;
    
    let score = c_norm.powf(2.0) * l_norm;
    
    1.0 + (score * 20.0)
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

