use color_name::{css::COLORS_DATA, css::Color};

pub trait ColorHackTrait {
    /// Get exact colour name if there's no data it return "404".
    fn name_static(rgb: [u8; 3]) -> &'static str;

    /// Get closest colour name match the provided rgb data array.
    fn similar_static(rgb: [u8; 3]) -> &'static str;
}

pub fn euclidean_distance(x: [u8; 3], y: [u8; 3]) -> u128 {
    /*See https://en.m.wikipedia.org/wiki/Euclidean_distance#Squared_Euclidean_distance*/
    let r: u128 = ((x[0] as i16 - y[0] as i16) as isize).pow(2) as u128;
    let g: u128 = ((x[1] as i16 - y[1] as i16) as isize).pow(2) as u128;
    let b: u128 = ((x[2] as i16 - y[2] as i16) as isize).pow(2) as u128;

    r + g + b
}

impl ColorHackTrait for Color {
    /// Get exact colour name if there's no data it return "404".
    fn name_static(rgb: [u8; 3]) -> &'static str {
        for (name, value) in COLORS_DATA.iter() {
            if value == &rgb {
                return name;
            }
        }

        "404"
    }

    /// Get closest colour name match the provided rgb data array.
    fn similar_static(rgb: [u8; 3]) -> &'static str {
        let c = Self::name_static(rgb);
        if c == "404" {
            let mut current_closest_distance = u128::MAX;
            let mut current_closest_keyword = "";

            for (name, value) in COLORS_DATA.iter() {
                // Compute comparative distance
                let distance = euclidean_distance(rgb, *value);

                if value == &rgb {
                    return name;
                }
                // Check if its less, if so set as closest
                #[allow(unused_parens)]
                if (distance < current_closest_distance) {
                    current_closest_distance = distance;
                    current_closest_keyword = name;
                }
            }
            current_closest_keyword
        } else {
            &c
        }
    }
}
