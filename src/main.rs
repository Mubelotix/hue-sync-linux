use anyhow::{Context, Result};
use std::collections::HashMap;
use std::ptr;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::shm::{ConnectionExt as ShmConnectionExt, Seg as ShmSeg};
use x11rb::protocol::xproto::{ImageFormat, Window};

fn main() -> Result<()> {
    let (conn, screen_num) = x11rb::connect(None).context("Failed to connect to X11")?;
    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;
    let width = screen.width_in_pixels;
    let height = screen.height_in_pixels;
    let _visual = screen.root_visual;
    let depth = screen.root_depth;

    println!("Screen: {}x{} (depth: {})", width, height, depth);

    // Check for SHM extension
    if conn
        .extension_information(x11rb::protocol::shm::X11_EXTENSION_NAME)?
        .is_none()
    {
        anyhow::bail!("X11 SHM extension not available");
    }

    // Allocate Shared Memory
    // We need enough space for Width * Height * 4 bytes (assuming 32-bit depth BGRA/BGRx)
    // Even if depth is 24, typically 32-bit alignment is used for XShm.
    let size = (width as usize) * (height as usize) * 4;
    let (_shm_id, shm_ptr, shm_seg) = setup_shm(&conn, size)?;

    println!("SHM initialized. Starting capture loop...");

    loop {
        capture_and_process(&conn, shm_seg, shm_ptr, root, width, height, depth)?;
        // Simple sleep to prevent 100% CPU if X server is slow, though this is "every frame"
        // so we typically want to go as fast as possible or sync with VBlank (not implemented here).
        // For this task "every frame" usually implies "poll as fast as reasonable".
        // Adding a tiny yield might be good, but let's run hot for now as requested.
        std::thread::sleep(std::time::Duration::from_millis(16)); // ~60 FPS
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
    // We can mark the segment for deletion immediately so it cleans up if we crash
    // (though X server needs to attach first).
    // Actually, good practice is to attach, then mark IPC_RMID.
    
    // Attach to X11
    conn.shm_attach(shm_seg, shm_id as u32, false)?;
    
    // Mark for deletion on OS side (auto-cleanup when process exits)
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
    // Request image into shared memory
    let cookie = conn.shm_get_image(
        root,
        0,
        0,
        width,
        height,
        !0, // All planes
        ImageFormat::Z_PIXMAP.into(),
        shm_seg,
        0,
    )?;
    
    let _reply = cookie.reply().context("Failed to get image")?;
    
    // Process the data
    // Assuming 32-bit BGRA or BGRx for standard Linux desktops
    // The data is at shm_ptr.
    // The visual usually defines the mask (Red, Green, Blue).
    // For simplicity, we assume standard BGR layout (Blue=0, Green=1, Red=2).
    
    let len = (width as usize) * (height as usize) * 4;
    let data = unsafe { std::slice::from_raw_parts(shm_ptr, len) };
    
    let dominant = find_dominant_color(data);
    
    println!("Dominant Color: RGB({}, {}, {})", dominant.0, dominant.1, dominant.2);
    
    Ok(())
}

fn find_dominant_color(data: &[u8]) -> (u8, u8, u8) {
    let mut counts: HashMap<(u8, u8, u8), u32> = HashMap::new();
    
    // Step by 4 to read pixel by pixel (4 bytes per pixel)
    // Optimization: Skip pixels to speed up. E.g., read every 10th pixel.
    let step_pixels = 10;
    let stride = 4 * step_pixels;
    
    for chunk in data.chunks_exact(stride) {
        // chunk[0] = B, chunk[1] = G, chunk[2] = R
        // Handle potential different bit depths or layouts? 
        // Most linux X11 is BGRA 8888.
        if chunk.len() >= 3 {
             let b = chunk[0];
             let g = chunk[1];
             let r = chunk[2];
             
             // Simple quantization to group similar colors?
             // Or just exact match. Let's try exact match first.
             *counts.entry((r, g, b)).or_insert(0) += 1;
        }
    }
    
    counts
        .into_iter()
        .max_by_key(|&(_, count)| count)
        .map(|(color, _)| color)
        .unwrap_or((0, 0, 0))
}
