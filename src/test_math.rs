
fn main() {
    let l: f32 = 40.0;
    let a: f32 = 70.0;
    let b: f32 = 60.0;
    
    let (x_val, y_val, z_val) = lab_to_xyz(l, a, b);
    let sum = x_val + y_val + z_val;
    let x = x_val / sum;
    let y = y_val / sum;
    
    println!("Lab({}, {}, {}) -> XYZ({}, {}, {}) -> xy({}, {})", l, a, b, x_val, y_val, z_val, x, y);
}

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

fn lab_f_inv(t: f32) -> f32 {
    let delta = 6.0 / 29.0;
    if t > delta {
        t * t * t
    } else {
        3.0 * delta * delta * (t - 4.0 / 29.0)
    }
}
