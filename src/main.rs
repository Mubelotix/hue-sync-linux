use anyhow::{Context, Result};
use color_name::css::Color;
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
use std::time::Instant;

use x11rb::protocol::randr::ConnectionExt as RandrConnectionExt;

use crate::color::ColorHackTrait;

mod color;

#[derive(Serialize, Deserialize)]
struct AppConfig {
    ip: String,
    username: String,
    monitor_index: Option<usize>,
    #[serde(default = "default_stability")]
    stability_bonus: f32,
}

fn default_stability() -> f32 { 1.0 }

#[derive(Debug, Clone, Copy, PartialEq)]
struct ColorStats {
    r: u8,
    g: u8,
    b: u8,
    count: u32,
    score: f32, // Weighted count
}

type FrameSignature = HashMap<&'static str, f32>;

fn diff_signatures(sig1: &FrameSignature, sig2: &FrameSignature) -> f32 {
    let mut keys: HashSet<&'static str> = HashSet::new();
    for k in sig1.keys() { keys.insert(k); }
    for k in sig2.keys() { keys.insert(k); }

    let mut diff = 0.0;
    for k in keys {
        let v1 = sig1.get(k).unwrap_or(&0.0);
        let v2 = sig2.get(k).unwrap_or(&0.0);
        diff += (v1 - v2).abs();
    }
    diff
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

    let mut last_light_colors: Vec<Option<(u8, u8, u8)>> = vec![None; light_ids.len()];
    let mut last_signature: Option<FrameSignature> = None;

    // Loop
    loop {
        let loop_start = Instant::now();
        // Capture
        let (palette, is_cut) = match capture_and_process(
            &conn, shm_seg, shm_ptr, root, x_offset, y_offset, width, height, depth, &mut last_signature
        ) {
            Ok(res) => res,
            Err(e) => {
                eprintln!("Capture failed: {:?}", e);
                tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
                continue;
            }
        };

        // If scene changed (cut), reset stability (history)
        if is_cut {
            last_light_colors.fill(None);
        }
        
        if palette.is_empty() {
             tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
             continue;
        }

        let t1 = Instant::now();
        // Only consider top N candidates
        let palette: Vec<ColorStats> = palette.into_iter().take(8).collect();

        // 1. Prepare candidates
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
                    color_dist_rgb(*prev, (cand.r, cand.g, cand.b))
                } else {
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
        
        // Safety fallback
        for i in 0..light_ids.len() {
            if new_assignments[i].is_none() {
                 if let Some(c_idx) = used_candidates.iter().position(|&used| !used) {
                     new_assignments[i] = Some(candidates[c_idx]);
                     used_candidates[c_idx] = true;
                 } else {
                      if let Some(first) = candidates.first() {
                           new_assignments[i] = Some(*first);
                      }
                 }
            }
        }

        let t_match = t1.elapsed();

        let t2 = Instant::now();

        for (i, light_id) in light_ids.iter().enumerate() {
            if let Some(color) = new_assignments[i] {
                let curr_val = (color.r, color.g, color.b);
                
                // Compare with last state
                if let Some(last) = last_light_colors[i] {
                    // Check if change is significant enough (Distance ~10 in RGB)
                    if color_dist_rgb(last, curr_val) < 10.0 {
                         continue;
                    }
                }
                last_light_colors[i] = Some(curr_val);
    
                // Convert RGB to xy directly
                let (x, y) = rgb_to_xy(color.r, color.g, color.b);

                // Brightness: Max(RGB) mapped to 0-100
                let max_c = color.r.max(color.g).max(color.b) as f32;
                let bri_val = (max_c / 255.0 * 100.0).clamp(0.0, 100.0);
                    
                // Dynamic transition time
                // If colors are close (small change), move slowly (smooth).
                // If colors are far (drastic change), move fast.
                let dist = if let Some(last) = last_light_colors[i] {
                    color_dist_rgb(last, curr_val)
                } else {
                    100.0
                };
                
                let transition_time = if is_cut {
                    0 
                } else if dist < 40.0 {
                    500 // 500ms (Smooth)
                } else {
                    100 // 100ms (Fast)
                };

                let cmd = CommandLight::default()
                    .on()
                    .with_brightness(bri_val)
                    .with_xy(x, y)
                    .with_transition_time(transition_time);
                
                let bridge = auth_bridge.clone();
                let id = light_id.clone();
                
                let i_copy = i; 
                tokio::spawn(async move {
                    match bridge.set_light_state(&id, &cmd).await {
                        Ok(_) => {
                             // println!("Sent to #{}: xy({:.3}, {:.3}) bri({})", i_copy, x, y, bri_val);
                        },
                        Err(e) => {
                             eprintln!("Error sending to #{}: {:?}", i_copy, e);
                        }
                    }
                });
            }
        }
        
        let t_send = t2.elapsed();
        
        println!("[Perf] Match: {:.1}ms | Send: {:.1}ms | Total Loop: {:.1}ms", 
            t_match.as_secs_f64() * 1000.0,
            t_send.as_secs_f64() * 1000.0,
            loop_start.elapsed().as_secs_f64() * 1000.0
        );
        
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
    last_signature: &mut Option<FrameSignature>,
) -> Result<(Vec<ColorStats>, bool)> {
    let start = Instant::now();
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
    let t_capture = start.elapsed();
    
    let len = (width as usize) * (height as usize) * 4;
    let data = unsafe { std::slice::from_raw_parts(shm_ptr, len) };
    
    let t_analysis_start = Instant::now();
    let (stats, current_sig) = analyze_colors(data);
    let t_analysis = t_analysis_start.elapsed();
    
    // Detect Scene Change
    let mut is_cut = false;
    if let Some(last) = last_signature {
        let diff = diff_signatures(last, &current_sig);
        // Threshold: 0.5 means ~25% of the screen changed color buckets effectively
        // Since max diff is 2.0 (complete disjoint), 0.5 is significant but allows some noise.
        if diff > 0.5 {
            is_cut = true;
            println!("!!! SCENE CUT DETECTED (Diff: {:.3}) !!!", diff);
        }
    }
    *last_signature = Some(current_sig);

    println!("--- Frame Palette (RGB) ---");
    println!(" [Timing] X11: {:.2}ms | Analysis: {:.2}ms", 
        t_capture.as_secs_f64() * 1000.0, 
        t_analysis.as_secs_f64() * 1000.0
    );

    for (i, stat) in stats.iter().take(5).enumerate() {
        let name = Color::similar_static([stat.r, stat.g, stat.b]);
        
        println!(
            "#{}: RGB({}, {}, {}) ({}) | Count: {} | Score: {:.0}",
            i + 1, stat.r, stat.g, stat.b, name, stat.count, stat.score
        );
    }
    
    println!("---------------------------");
    
    Ok((stats, is_cut))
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

fn analyze_colors(data: &[u8]) -> (Vec<ColorStats>, FrameSignature) {
    let t_start = Instant::now();
    let mut groups: HashMap<&'static str, (u64, u64, u64, u32)> = HashMap::new();
    let mut color_name_cache: HashMap<(u8, u8, u8), &'static str> = HashMap::new();
    let mut total_pixels = 0u32;
    
    let step_pixels = 5; 
    let stride = 4 * step_pixels;
    
    for chunk in data.chunks_exact(stride) {
        if chunk.len() >= 3 {
            let b = chunk[0];
            let g = chunk[1];
            let r = chunk[2];
             
            let name = color_name_cache.entry((r, g, b)).or_insert_with(|| {
                Color::similar_static([r, g, b])
            });
             
            let entry = groups.entry(name).or_insert((0, 0, 0, 0));
            entry.0 += r as u64;
            entry.1 += g as u64;
            entry.2 += b as u64;
            entry.3 += 1;
            total_pixels += 1;
        }
    }
    let t_grouping = t_start.elapsed();

    // Build Signature
    let t_sig_start = Instant::now();
    let mut signature = FrameSignature::new();
    if total_pixels > 0 {
        for (name, (_, _, _, count)) in &groups {
            signature.insert(name, *count as f32 / total_pixels as f32);
        }
    }
    let t_signature = t_sig_start.elapsed();
    
    let t_score_start = Instant::now();
    let mut candidates: Vec<ColorStats> = groups.into_iter().map(|(_name, (sr, sg, sb, count))| {
        let avg_r = (sr / count as u64) as u8;
        let avg_g = (sg / count as u64) as u8;
        let avg_b = (sb / count as u64) as u8;
        
        // Calculate weight based on colorfulness (saturation)
        let r_f = avg_r as f32;
        let g_f = avg_g as f32;
        let b_f = avg_b as f32;
        
        let max = r_f.max(g_f).max(b_f);
        let min = r_f.min(g_f).min(b_f);
        let delta = max - min; // Crude saturation/chroma proxy
        
        // Boost factor: 
        // If gray (delta low), weight ~ 1.0
        // If colorful (delta high), weight up to 20.0
        let saturation_score = delta / 255.0; // 0.0 to 1.0
        let weight = 1.0 + (saturation_score * saturation_score * 30.0);
        
        // Penalize very dark colors
        let weight = if max < 30.0 { weight * 0.1 } else { weight };

        let final_count = count as f32 * weight;

        ColorStats {
            r: avg_r,
            g: avg_g,
            b: avg_b,
            count: count as u32,
            score: final_count,
        }
    })
    .collect();
    let t_scoring = t_score_start.elapsed();
        
    let t_sort_start = Instant::now();
    candidates.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    let t_sorting = t_sort_start.elapsed();
    
    println!("   [Analysis Perf] Group: {:.2}ms | Sig: {:.2}ms | Score: {:.2}ms | Sort: {:.2}ms",
        t_grouping.as_secs_f64() * 1000.0,
        t_signature.as_secs_f64() * 1000.0,
        t_scoring.as_secs_f64() * 1000.0,
        t_sorting.as_secs_f64() * 1000.0
    );
    
    (candidates, signature)
}

fn color_dist_rgb(c1: (u8, u8, u8), c2: (u8, u8, u8)) -> f32 {
    let (r1, g1, b1) = (c1.0 as f32, c1.1 as f32, c1.2 as f32);
    let (r2, g2, b2) = (c2.0 as f32, c2.1 as f32, c2.2 as f32);
    ((r1-r2).powi(2) + (g1-g2).powi(2) + (b1-b2).powi(2)).sqrt()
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
    let z = r * 0.0193339 + g * 0.1191920 + b * 0.9503041;
    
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

