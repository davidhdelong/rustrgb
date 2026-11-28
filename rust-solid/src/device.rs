use std::io::ErrorKind;
use std::net::{Ipv4Addr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, ensure, Result};
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::gpio::{OutputPin, PinDriver, Pull};
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::hal::rmt::{
    config::{MemoryAccess, TransmitConfig, TxChannelConfig},
    encoder::{BytesEncoder, BytesEncoderConfig},
    PinState, Pulse, PulseTicks, Symbol, TxChannelDriver,
};
use esp_idf_svc::hal::units::Hertz;
use esp_idf_svc::nvs::{EspDefaultNvs, EspDefaultNvsPartition};
use esp_idf_svc::sys::{self, esp};
use esp_idf_svc::wifi::{
    AccessPointConfiguration, AuthMethod, ClientConfiguration, Configuration, EspWifi, WifiDeviceId,
};
use serde::{Deserialize, Serialize};
use wled_solid::{hue::Bridge, light::Light, PIXELS};

const SSDP_GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const WIFI_KEY: &str = "station";
const WIFI_RETRY: Duration = Duration::from_secs(15);
const BUTTON_DEBOUNCE: Duration = Duration::from_millis(50);
const RESET_HOLD: Duration = Duration::from_secs(6);

#[derive(Clone, Debug)]
pub struct Network {
    pub ip: Ipv4Addr,
    pub rssi: i8,
    pub channel: u8,
}

impl Default for Network {
    fn default() -> Self {
        Self {
            ip: Ipv4Addr::UNSPECIFIED,
            rssi: 0,
            channel: 0,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct Credentials {
    ssid: String,
    password: String,
}

impl Credentials {
    pub fn save(&self, nvs: &EspDefaultNvs) -> Result<()> {
        nvs.set_blob(WIFI_KEY, &serde_json::to_vec(self)?)?;
        Ok(())
    }

    pub fn station(&self) -> Result<ClientConfiguration> {
        ensure!(
            !self.ssid.is_empty() && !self.ssid.contains('\0'),
            "Enter a valid network name"
        );
        ensure!(
            !self.password.contains('\0')
                && ((8..=63).contains(&self.password.len())
                    || (self.password.len() == 64
                        && self.password.bytes().all(|b| b.is_ascii_hexdigit()))),
            "Enter a WPA password of 8–63 bytes or a 64-digit hexadecimal key"
        );
        Ok(ClientConfiguration {
            ssid: self
                .ssid
                .as_str()
                .try_into()
                .map_err(|_| anyhow!("Network name exceeds 32 bytes"))?,
            auth_method: AuthMethod::WPA2Personal,
            password: self
                .password
                .as_str()
                .try_into()
                .map_err(|_| anyhow!("Password is too long"))?,
            ..Default::default()
        })
    }
}

pub fn run() -> Result<()> {
    let peripherals = Peripherals::take()?;
    let mut leds = Pixels::new(peripherals.pins.gpio16)?;
    leds.show([0; 4])?;
    let button = PinDriver::input(peripherals.pins.gpio0, Pull::Up)?;

    let nvs = EspDefaultNvsPartition::take()?;
    let settings = EspDefaultNvs::new(nvs.clone(), "wled-solid", true)?;
    let mut wifi = EspWifi::new(peripherals.modem, EspSystemEventLoop::take()?, Some(nvs))?;
    // Store the station credentials as one committed NVS value under our own namespace.
    esp!(unsafe { sys::esp_wifi_set_storage(sys::wifi_storage_t_WIFI_STORAGE_RAM) })?;
    let mac = wifi.get_mac(WifiDeviceId::Sta)?;
    let bridge = Arc::new(Bridge::new(mac));
    let mut saved = [0; 768];
    let station = settings
        .get_blob(WIFI_KEY, &mut saved)?
        .and_then(|data| serde_json::from_slice::<Credentials>(data).ok())
        .and_then(|credentials| credentials.station().ok());

    let Some(station) = station else {
        return provision(&mut wifi, &bridge, settings);
    };

    wifi.set_configuration(&Configuration::Client(station))?;
    wifi.start()?;
    esp!(unsafe { sys::esp_wifi_set_ps(sys::wifi_ps_type_t_WIFI_PS_NONE) })?;

    let light = Arc::new(Mutex::new(Light::default()));
    let network = Arc::new(Mutex::new(Network::default()));
    let _server = crate::web::controller(light.clone(), bridge.clone(), network.clone())?;
    let mut pixel = [0; 4];
    let mut ssdp = None;
    let mut ssdp_retry = Instant::now();
    let mut next_connect = Instant::now();
    let mut next_stats = Instant::now();
    let mut button_down = None;
    let mut ip = Ipv4Addr::UNSPECIFIED;

    loop {
        let now = Instant::now();
        let connected = wifi.is_connected().unwrap_or(false);
        let current_ip = if connected {
            wifi.sta_netif()
                .get_ip_info()
                .map(|info| info.ip)
                .unwrap_or(Ipv4Addr::UNSPECIFIED)
        } else {
            Ipv4Addr::UNSPECIFIED
        };

        if current_ip != ip {
            ip = current_ip;
            ssdp = None;
            ssdp_retry = now;
            next_stats = now;
            if !ip.is_unspecified() {
                log::info!("WLED Solid is available at http://{ip}/");
            } else {
                next_connect = now;
            }
        }

        if now >= next_stats {
            let info = wifi.get_ap_info().ok().filter(|_| !ip.is_unspecified());
            *network.lock().unwrap() = Network {
                ip,
                rssi: info.as_ref().map_or(0, |ap| ap.signal_strength),
                channel: info.map_or(0, |ap| ap.channel),
            };
            next_stats = now + Duration::from_secs(2);
        }

        if ip.is_unspecified() {
            if now >= next_connect {
                // A station can associate without completing DHCP. Start a fresh attempt
                // if there is still no usable address when the retry interval expires.
                let _ = wifi.disconnect();
                if let Err(error) = wifi.connect() {
                    log::warn!("Wi-Fi connection attempt failed: {error}");
                }
                next_connect = now + WIFI_RETRY;
            }
        } else {
            if ssdp.is_none() && now >= ssdp_retry {
                match discovery_socket(ip) {
                    Ok(socket) => ssdp = Some(socket),
                    Err(error) => log::warn!("Alexa discovery socket: {error}"),
                }
                ssdp_retry = now + Duration::from_secs(5);
            }
            if let Some(socket) = &ssdp {
                if let Err(error) = poll_discovery(socket, &bridge, ip) {
                    log::warn!("Alexa discovery socket: {error}");
                    ssdp = None;
                }
            }
        }

        if button.is_low() {
            let pressed = *button_down.get_or_insert(now);
            if now.duration_since(pressed) >= RESET_HOLD {
                settings.remove(WIFI_KEY)?;
                log::info!("Wi-Fi settings cleared. Release the button to restart.");
                while button.is_low() {
                    thread::sleep(BUTTON_DEBOUNCE);
                }
                unsafe { sys::esp_restart() };
            }
        } else if let Some(pressed) = button_down.take() {
            if now.duration_since(pressed) >= BUTTON_DEBOUNCE {
                let mut light = light.lock().unwrap();
                light.on = !light.on;
            }
        }

        let desired = light.lock().unwrap().wire_pixel().0;
        if desired != pixel {
            leds.show(desired)?;
            pixel = desired;
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn provision(wifi: &mut EspWifi<'_>, bridge: &Bridge, nvs: EspDefaultNvs) -> Result<()> {
    let suffix = &bridge.mac[6..];
    let ssid = format!("WLED-Solid-{suffix}");
    let password = format!("{:08x}{:08x}", unsafe { sys::esp_random() }, unsafe {
        sys::esp_random()
    });
    wifi.set_configuration(&Configuration::AccessPoint(AccessPointConfiguration {
        ssid: ssid
            .as_str()
            .try_into()
            .map_err(|_| anyhow!("Setup SSID is too long"))?,
        password: password
            .as_str()
            .try_into()
            .map_err(|_| anyhow!("Setup password is too long"))?,
        auth_method: AuthMethod::WPA2Personal,
        max_connections: 2,
        ..Default::default()
    }))?;
    wifi.start()?;
    let address = wifi.ap_netif().get_ip_info()?.ip;
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    let server = crate::web::setup(nvs, send)?;
    println!(
        "Wi-Fi setup: connect to {ssid} with password {password}, then open http://{address}/"
    );
    receive.recv()?;
    thread::sleep(Duration::from_secs(2));
    drop(server);
    unsafe { sys::esp_restart() }
}

fn discovery_socket(ip: Ipv4Addr) -> std::io::Result<UdpSocket> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 1900))?;
    socket.join_multicast_v4(&SSDP_GROUP, &ip)?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}

fn poll_discovery(socket: &UdpSocket, bridge: &Bridge, ip: Ipv4Addr) -> std::io::Result<()> {
    let mut packet = [0; 1024];
    for _ in 0..8 {
        match socket.recv_from(&mut packet) {
            Ok((length, source)) => {
                if let Some(response) = bridge.discovery_response(&packet[..length], ip) {
                    if let Err(error) = socket.send_to(response.as_bytes(), source) {
                        log::debug!("SSDP reply to {source} failed: {error}");
                    }
                }
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => break,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

struct Pixels<'a> {
    // Drop the channel before releasing the encoder and buffer it uses.
    channel: TxChannelDriver<'a>,
    encoder: BytesEncoder,
    data: Box<[u8]>,
}

impl<'a> Pixels<'a> {
    fn new(pin: impl OutputPin + 'a) -> Result<Self> {
        let channel = TxChannelDriver::new(
            pin,
            &TxChannelConfig {
                resolution: Hertz(20_000_000),
                memory_access: MemoryAccess::Indirect {
                    memory_block_symbols: 256,
                },
                transaction_queue_depth: 1,
                interrupt_priority: 3,
                ..Default::default()
            },
        )?;
        let symbol = |high, low| {
            Symbol::new(
                Pulse::new(PinState::High, PulseTicks::new(high).unwrap()),
                Pulse::new(PinState::Low, PulseTicks::new(low).unwrap()),
            )
        };
        let encoder = BytesEncoder::with_config(&BytesEncoderConfig {
            bit0: symbol(6, 18),
            bit1: symbol(12, 12),
            msb_first: true,
            ..Default::default()
        })?;
        Ok(Self {
            channel,
            encoder,
            data: vec![0; PIXELS * 4].into_boxed_slice(),
        })
    }

    fn show(&mut self, wire_pixel: [u8; 4]) -> Result<()> {
        for pixel in self.data.chunks_exact_mut(4) {
            pixel.copy_from_slice(&wire_pixel);
        }
        // The buffer and encoder stay in place until RMT completes. Restart if
        // completion fails so neither allocation can be freed with RMT active.
        unsafe {
            self.channel
                .start_send(&mut self.encoder, &self.data, &TransmitConfig::default())?;
        }
        if let Err(error) = self.channel.wait_all_done(Some(Duration::from_millis(100))) {
            log::error!("LED transmission stalled: {error}");
            unsafe { sys::esp_restart() };
        }
        // The output idles low after TX. Hold it there for the pixel reset/latch.
        thread::sleep(Duration::from_millis(1));
        Ok(())
    }
}
