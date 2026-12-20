use ace_protocol::PairingInfo;
use chrono::{Duration, Utc};
use qrcode::{QrCode, render::svg, render::unicode};
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::net::UdpSocket;
use std::process::Command;

pub fn generate_token() -> String {
    let mut bytes = [0u8; 24];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

pub fn hash_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

/// Discovers LAN IP and Tailscale IP (if available) so phones & tablets can pair instantly.
pub fn discover_endpoints(port: u16) -> (Vec<String>, Option<String>) {
    let mut lan_urls = Vec::new();

    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                let ip = addr.ip();
                if !ip.is_loopback() {
                    lan_urls.push(format!("http://{}:{}", ip, port));
                }
            }
        }
    }

    // Detect Tailscale IPv4 without ever blocking on a stopped tailscaled socket
    let tailscale_url = detect_tailscale_ipv4().map(|ip| format!("http://{}:{}", ip, port));

    if lan_urls.is_empty() {
        lan_urls.push(format!("http://127.0.0.1:{}", port));
    }

    (lan_urls, tailscale_url)
}

fn detect_tailscale_ipv4() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        if !std::path::Path::new("/sys/class/net/tailscale0").exists() {
            return None;
        }
        return Command::new("ip")
            .args(["-4", "-o", "addr", "show", "tailscale0"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .split_whitespace()
                    .nth(3)
                    .and_then(|cidr| cidr.split('/').next())
                    .map(|s| s.to_string())
            });
    }

    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

pub fn build_pairing_info(port: u16, token: String, address: std::net::IpAddr) -> PairingInfo {
    let (lan_urls, tailscale_url) = if address.is_unspecified() {
        discover_endpoints(port)
    } else {
        (
            vec![format!(
                "http://{}",
                std::net::SocketAddr::new(address, port)
            )],
            None,
        )
    };
    let primary = tailscale_url.as_ref().unwrap_or(&lan_urls[0]);
    let pair_url = format!("{}/#pair={}", primary, token);

    pairing_info(pair_url, token, lan_urls, tailscale_url)
}
pub fn pairing_info(
    pair_url: String,
    token: String,
    lan_urls: Vec<String>,
    tailscale_url: Option<String>,
) -> PairingInfo {
    let qr_svg = QrCode::new(pair_url.as_bytes())
        .map(|code| {
            code.render::<svg::Color>()
                .min_dimensions(220, 220)
                .dark_color(svg::Color("#12141C"))
                .light_color(svg::Color("#EFFBF9"))
                .quiet_zone(true)
                .build()
        })
        .unwrap_or_default();

    PairingInfo {
        pair_url,
        token,
        lan_urls,
        tailscale_url,
        qr_svg,
        expires_at: Utc::now() + Duration::minutes(15),
    }
}

pub fn render_terminal_qr(url: &str) -> String {
    QrCode::new(url.as_bytes())
        .map(|code| {
            code.render::<unicode::Dense1x2>()
                .dark_color(unicode::Dense1x2::Light)
                .light_color(unicode::Dense1x2::Dark)
                .quiet_zone(true)
                .build()
        })
        .unwrap_or_else(|_| url.to_string())
}
