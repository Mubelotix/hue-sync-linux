use std::time::Duration;

use anyhow::{Context, Result, ensure};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use reqwest::{Client, Response, Url};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone)]
pub struct HomeAssistant {
    client: Client,
    base_url: Url,
}

#[derive(Deserialize)]
pub struct LightEntity {
    pub entity_id: String,
    attributes: EntityAttributes,
}

#[derive(Deserialize)]
struct EntityAttributes {
    friendly_name: Option<String>,
    supported_color_modes: Option<Vec<String>>,
}

impl LightEntity {
    pub fn name(&self) -> &str {
        self.attributes
            .friendly_name
            .as_deref()
            .unwrap_or(&self.entity_id)
    }

    fn supports_color(&self) -> bool {
        self.entity_id.starts_with("light.")
            && self
                .attributes
                .supported_color_modes
                .iter()
                .flatten()
                .any(|mode| matches!(mode.as_str(), "hs" | "xy" | "rgb" | "rgbw" | "rgbww"))
    }
}

impl HomeAssistant {
    pub fn new(url: &str, token: &str) -> Result<Self> {
        let url = url.trim().trim_end_matches('/');
        let base_url = Url::parse(&format!("{url}/")).context("Invalid Home Assistant URL")?;
        ensure!(
            matches!(base_url.scheme(), "http" | "https")
                && base_url.has_host()
                && base_url.username().is_empty()
                && base_url.password().is_none()
                && base_url.query().is_none()
                && base_url.fragment().is_none(),
            "Home Assistant URL must be an HTTP(S) base URL without credentials, query, or fragment"
        );

        let token = token.trim();
        ensure!(!token.is_empty(), "HA_TOKEN is empty");
        let mut auth = HeaderValue::from_str(&format!("Bearer {token}"))
            .context("HA_TOKEN contains invalid characters")?;
        auth.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, auth);
        let client = Client::builder()
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(3))
            .build()?;
        Ok(Self { client, base_url })
    }

    pub async fn color_lights(&self) -> Result<Vec<LightEntity>> {
        let url = self.base_url.join("api/states")?;
        let response = self
            .client
            .get(url)
            .send()
            .await
            .context("Could not reach Home Assistant")?;
        check_status(&response).context("Could not list Home Assistant lights")?;
        let mut lights: Vec<LightEntity> = response
            .json()
            .await
            .context("Invalid Home Assistant states response")?;
        lights.retain(LightEntity::supports_color);
        lights.sort_by(|a, b| a.entity_id.cmp(&b.entity_id));
        Ok(lights)
    }

    pub async fn set_light(&self, id: &str, rgb: (u8, u8, u8)) -> Result<()> {
        let (service, data) = light_command(id, rgb);
        let url = self.base_url.join(service)?;
        let response = self.client.post(url).json(&data).send().await?;
        check_status(&response)
    }
}

fn check_status(response: &Response) -> Result<()> {
    if response.status().is_redirection() {
        anyhow::bail!(
            "Home Assistant returned HTTP {}; use the final Home Assistant base URL in config.json",
            response.status()
        );
    }
    ensure!(
        response.status().is_success(),
        "Home Assistant returned HTTP {}",
        response.status()
    );
    Ok(())
}

fn light_command(id: &str, (r, g, b): (u8, u8, u8)) -> (&'static str, Value) {
    let brightness = r.max(g).max(b);
    if brightness == 0 {
        return (
            "api/services/light/turn_off",
            json!({"entity_id": id, "transition": 0}),
        );
    }
    (
        "api/services/light/turn_on",
        json!({
            "entity_id": id,
            "brightness": brightness,
            "xy_color": rgb_to_xy(r, g, b),
            "transition": 0,
        }),
    )
}

fn rgb_to_xy(r: u8, g: u8, b: u8) -> (f32, f32) {
    let linear = |channel: u8| {
        let channel = f32::from(channel) / 255.0;
        if channel > 0.04045 {
            ((channel + 0.055) / 1.055).powf(2.4)
        } else {
            channel / 12.92
        }
    };
    let (r, g, b) = (linear(r), linear(g), linear(b));
    let x = r * 0.4124564 + g * 0.3575761 + b * 0.1804375;
    let y = r * 0.2126729 + g * 0.7151522 + b * 0.0721750;
    let z = r * 0.0193339 + g * 0.119_192 + b * 0.9503041;

    let sum = x + y + z;
    (x / sum, y / sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_base_url_path_prefix_with_or_without_a_trailing_slash() {
        for url in [
            "https://example.com/homeassistant",
            "https://example.com/homeassistant/",
        ] {
            let home_assistant = HomeAssistant::new(url, "test-token").unwrap();
            let endpoint = home_assistant.base_url.join("api/states").unwrap();
            assert_eq!(
                endpoint.as_str(),
                "https://example.com/homeassistant/api/states"
            );
        }
    }

    #[test]
    fn switches_off_for_black_and_sends_color_for_a_visible_palette() {
        let (service, off) = light_command("light.test", (0, 0, 0));
        assert_eq!(service, "api/services/light/turn_off");
        assert_eq!(off, json!({"entity_id": "light.test", "transition": 0}));

        let (service, red) = light_command("light.test", (128, 0, 0));
        assert_eq!(service, "api/services/light/turn_on");
        assert_eq!(red["entity_id"], "light.test");
        assert_eq!(red["brightness"], 128);
        assert_eq!(red["transition"], 0);
        assert!(red["xy_color"][0].as_f64().unwrap() > 0.6);
    }
}
