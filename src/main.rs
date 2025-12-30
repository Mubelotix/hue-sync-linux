use anyhow::{Context, Result};
use std::collections::HashMap;
use std::ptr;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::shm::{ConnectionExt as ShmConnectionExt, Seg as ShmSeg};
use x11rb::protocol::xproto::{ImageFormat, Window};

#[derive(Debug, Clone, Copy)]
struct ColorStats {
    h: u16,   // 0-360
    s: u8,    // 0-100
    v: u8,    // 0-100
    count: u32,
    weight: f32,
    final_score: f32,
}

fn main() -> Result<()> {
    let (conn, screen_num) = x11rb::connect(None).context("Failed to connect to X11")?;
    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;
    let width = screen.width_in_pixels;
    let height = screen.height_in_pixels;
    let _visual = screen.root_visual;
    let depth = screen.root_depth;

    println!("Screen: {}x{} (depth: {})", width, height, depth);

    if conn
        .extension_information(x11rb::protocol::shm::X11_EXTENSION_NAME)?
        .is_none()
    {
        anyhow::bail!("X11 SHM extension not available");
    }

    let size = (width as usize) * (height as usize) * 4;
    let (_shm_id, shm_ptr, shm_seg) = setup_shm(&conn, size)?;

    println!("SHM initialized. Starting capture loop...");

    loop {
        capture_and_process(&conn, shm_seg, shm_ptr, root, width, height, depth)?;
        std::thread::sleep(std::time::Duration::from_millis(16));
    }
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

fn capture_and_process(
    conn: &impl Connection,
    shm_seg: ShmSeg,
    shm_ptr: *const u8,
    root: Window,
    width: u16,
    height: u16,
    _depth: u8,
) -> Result<()> {
    let cookie = conn.shm_get_image(
        root,
        0,
        0,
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
    
    let stats = analyze_colors(data);
    
    println!("--- Frame Palette (HSV) ---");
    for (i, stat) in stats.iter().take(5).enumerate() {
        // Convert back to RGB only for naming and display check
        let (r, g, b) = hsv_to_rgb(stat.h, stat.s, stat.v);
        let name = color_name::Color::similar([r, g, b]);
        
        println!(
            "#{}: HSV({:3}, {:3}%, {:3}%) - RGB({:3}, {:3}, {:3}) ({}) | W: {:.2} | Score: {:.0}",
            i + 1, stat.h, stat.s, stat.v, r, g, b, name, stat.weight, stat.final_score
        );
    }
    
    if let Some(winner) = stats.first() {
        let (r, g, b) = hsv_to_rgb(winner.h, winner.s, winner.v);
        let name = color_name::Color::similar([r, g, b]);
        println!("=> Primary: HSV({:3}, {:3}%, {:3}%) - RGB({:3}, {:3}, {:3}) ({})", 
            winner.h, winner.s, winner.v, r, g, b, name);
    }
    println!("---------------------------");
    
    Ok(())
}

fn analyze_colors(data: &[u8]) -> Vec<ColorStats> {
    let mut cluster_counts: HashMap<(u16, u8, u8), u32> = HashMap::new();
    
    // HSV Quantization Config
    let h_step = 15; // 360 / 15 = 24 bins
    let s_step = 5;  // 100 / 5 = 20 bins
    let v_step = 5;  // 100 / 5 = 20 bins

    let step_pixels = 10;
    let stride = 4 * step_pixels;
    
    for chunk in data.chunks_exact(stride) {
        if chunk.len() >= 3 {
            let b = chunk[0];
            let g = chunk[1];
            let r = chunk[2];
            
            let (h, s, v) = rgb_to_hsv(r, g, b);
            
            // Quantize
            let qh = (h / h_step) * h_step;
            let qs = (s / s_step) * s_step;
            let qv = (v / v_step) * v_step;
            
            *cluster_counts.entry((qh, qs, qv)).or_insert(0) += 1;
        }
    }
    
    let mut candidates: Vec<ColorStats> = cluster_counts
        .into_iter()
        .map(|((h, s, v), count)| {
            let weight = calculate_weight(h, s, v);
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
