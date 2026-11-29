#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use core::{
    cell::{Cell, RefCell},
    net::{Ipv4Addr, SocketAddrV4},
};

use embassy_executor::Spawner;
use embassy_futures::join::join3;
use embassy_net::{
    Config as NetConfig, Ipv4Cidr, Runner, Stack, StackResources, StaticConfigV4,
    udp::{PacketMetadata, UdpSocket},
};
use embassy_time::{Duration, Instant, Ticker, Timer, with_timeout};
use esp_backtrace as _;
use esp_hal::{
    clock::CpuClock,
    dma::{DmaRxBuf, DmaTxBuf},
    efuse,
    gpio::{Input, InputConfig, Pull},
    interrupt::software::SoftwareInterruptControl,
    ram,
    rng::Rng,
    spi::master::{Config as SpiConfig, Spi},
    time::Rate,
    timer::timg::TimerGroup,
};
use esp_println::println;
use esp_radio::wifi::{
    AuthenticationMethod, Config, ControllerConfig, Interface, PowerSaveMode, WifiController,
    ap::AccessPointConfig, sta::StationConfig,
};
use esp_storage::FlashStorage;
use static_cell::StaticCell;

mod animation;
mod http_origin;
mod hue;
mod light;
mod ota_metadata;
mod settings;
mod update;
mod web;
mod web_ui;
mod white_temperature;

use animation::{Pixel, Sweep, cap_frame};
use hue::Bridge;
use light::{Light, MAX_PIXELS};
use settings::{Credentials, SaveError, Store};

pub const NAME: &str = match option_env!("RUSTRGB_NAME") {
    Some(name) => name,
    None => "WLED Solid",
};
pub const PIXELS: usize = 270;
const AP_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 4, 1);
const BYTES_PER_PIXEL: usize = 16;
const LATCH_BYTES: usize = 64;
const FRAME_SIZE: usize = MAX_PIXELS * BYTES_PER_PIXEL + LATCH_BYTES;
const SSDP: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
static RESOURCES: StaticCell<StackResources<8>> = StaticCell::new();

esp_bootloader_esp_idf::esp_app_desc!();

#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    let p = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));
    esp_alloc::heap_allocator!(#[ram(reclaimed)] size: 64 * 1024);
    esp_alloc::heap_allocator!(size: 40 * 1024);
    let timer = TimerGroup::new(p.TIMG0);
    let interrupt = SoftwareInterruptControl::new(p.SW_INTERRUPT);
    esp_rtos::start(timer.timer0, interrupt.software_interrupt0);
    let startup = Instant::now();

    // SPI DMA supplies the entire GRBW waveform on GPIO 16 without ISR refills.
    let (rx, rd, tx, td) = esp_hal::dma_buffers!(4, FRAME_SIZE);
    let mut spi = Spi::new(
        p.SPI2,
        SpiConfig::default().with_frequency(Rate::from_khz(3200)),
    )
    .unwrap()
    .with_mosi(p.GPIO16)
    .with_dma(p.DMA_SPI2)
    .with_buffers(
        DmaRxBuf::new(rd, rx).unwrap(),
        DmaTxBuf::new(td, tx).unwrap(),
    );
    let mut frame = [0; FRAME_SIZE];
    let mut displayed = [[0; 4]; MAX_PIXELS];
    // Clear pixels that may still be lit if the controller reset while saving a shorter count.
    spi.write(fill_frame(&mut frame, &displayed, MAX_PIXELS))
        .unwrap();
    let mut spi = spi.into_async();

    let (mut store, mut settings) = Store::open(FlashStorage::new(p.FLASH));
    let rng = Rng::new();
    let bridge = Bridge::new(efuse::base_mac_address().as_bytes().try_into().unwrap());
    let ap_ssid = format!("WLED-Solid-{}", &bridge.mac[6..]);
    let mut wifi_status = "";
    let pending = match settings.begin_wifi_trial(|fallback| store.save(fallback)) {
        Ok(pending) => pending,
        Err(error) => {
            wifi_status = match error {
                SaveError::Unverified => {
                    "Could not verify the saved Wi-Fi trial. Using existing settings for this session."
                }
                SaveError::ReloadRequired => "Newer settings are on flash. Restart to reload them.",
                SaveError::Failed => {
                    "Could not save the Wi-Fi trial. Using existing network settings."
                }
            };
            println!("{wifi_status}");
            None
        }
    };
    let credentials = pending.as_ref().or(settings.wifi.as_ref());
    let setup = credentials.is_none();
    let config = credentials.map_or_else(|| access_point(&ap_ssid), station);
    let button = Input::new(p.GPIO0, InputConfig::default().with_pull(Pull::Up));
    let (mut wifi, interfaces) = match esp_radio::wifi::new(
        p.WIFI,
        ControllerConfig::default().with_initial_config(config),
    ) {
        Ok(radio) => radio,
        Err(error) if pending.is_some() => {
            println!("Could not initialize the trial Wi-Fi network: {error:?}");
            esp_hal::system::software_reset();
        }
        Err(error) => {
            println!("Could not initialize Wi-Fi: {error:?}");
            recover_without_wifi(button, &mut store, &settings, startup).await
        }
    };
    if settings.update_key.is_empty() {
        settings.update_key = format!(
            "{:08x}{:08x}{:08x}{:08x}",
            rng.random(),
            rng.random(),
            rng.random(),
            rng.random()
        );
        if store.save(&settings).is_err() {
            println!("Could not save the firmware update key. It is valid until reboot.");
        }
    }
    let _ = wifi.set_power_saving(PowerSaveMode::None);
    let network_config = if setup {
        NetConfig::ipv4_static(StaticConfigV4 {
            address: Ipv4Cidr::new(AP_IP, 24),
            gateway: Some(AP_IP),
            dns_servers: Default::default(),
        })
    } else {
        NetConfig::dhcpv4(Default::default())
    };
    let device = if setup {
        interfaces.access_point
    } else {
        interfaces.station
    };
    let (stack, runner) = embassy_net::new(
        device,
        network_config,
        RESOURCES.init(StackResources::new()),
        (u64::from(rng.random()) << 32) | u64::from(rng.random()),
    );
    spawner.spawn(net_task(runner).unwrap());
    if let Some(candidate) = pending {
        let fallback = if with_timeout(Duration::from_secs(40), join_station(&mut wifi, stack))
            .await
            .is_err()
        {
            Some("The new connection failed. Using the previous network.")
        } else {
            match settings.commit_wifi_trial(candidate, |connected| store.save(connected)) {
                Ok(()) => {
                    wifi_status = "Connected to the new network.";
                    None
                }
                Err(SaveError::Failed) => {
                    Some("Could not save the new network. Using the previous network.")
                }
                Err(SaveError::ReloadRequired) => {
                    Some("Newer settings are on flash. Restart to reload them.")
                }
                Err(SaveError::Unverified) => {
                    wifi_status =
                        "Connected to the new network. Could not verify that it was saved.";
                    println!("{wifi_status}");
                    None
                }
            }
        };
        if let Some(message) = fallback {
            wifi_status = message;
            println!("{message}");
            if let Some(saved) = &settings.wifi {
                if wifi.is_connected()
                    && !matches!(
                        with_timeout(Duration::from_secs(3), wifi.disconnect_async()).await,
                        Ok(Ok(_))
                    )
                {
                    esp_hal::system::software_reset();
                }
                if let Err(error) = wifi.set_config(&station(saved)) {
                    println!("Could not restore Wi-Fi configuration: {error:?}");
                    esp_hal::system::software_reset();
                }
            } else {
                esp_hal::system::software_reset();
            }
        }
    }
    let mut initial_light = Light::default();
    initial_light.set_led_count(settings.led_count);
    initial_light.set_current_limit_ma(settings.current_limit_ma);
    initial_light.set_white_temperature_kelvin(settings.white_temperature_kelvin);
    let light = RefCell::new(initial_light);
    let displayed_current_ma = Cell::new(initial_light.frame_current_ma(0));
    println!("{NAME} firmware {}", env!("CARGO_PKG_VERSION"));
    println!("Firmware update key: {}", settings.update_key);
    if setup {
        spawner.spawn(dhcp_task(stack).unwrap());
        println!("Wi-Fi setup: join {ap_ssid} with password 12345678 and visit http://{AP_IP}/");
    }
    let mut pressed = None;
    let clear_wifi = RefCell::new(false);
    join3(
        async {
            if setup {
                core::future::pending::<()>().await;
            } else {
                let mut discovery_started = false;
                loop {
                    join_station(&mut wifi, stack).await;
                    if let Some(ip) = stack.config_v4() {
                        println!("{NAME} ready at http://{}/", ip.address.address());
                    }
                    if !discovery_started {
                        spawner.spawn(
                            ssdp_task(
                                stack,
                                Bridge::new(
                                    efuse::base_mac_address().as_bytes().try_into().unwrap(),
                                ),
                            )
                            .unwrap(),
                        );
                        discovery_started = true;
                    }
                    stack.wait_link_down().await;
                }
            }
        },
        web::serve(
            stack,
            &bridge,
            &light,
            &mut store,
            &mut settings,
            setup,
            startup,
            wifi_status,
            &clear_wifi,
            &displayed_current_ma,
        ),
        async {
            let mut sweep = Sweep::new();
            let mut displayed_count = initial_light.led_count();
            let mut commanded = initial_light;
            let mut target = initial_light.wire_pixel().0;
            let mut next_frame = [[0; 4]; MAX_PIXELS];
            let mut retry_frame = false;
            let mut ticker = Ticker::every(Duration::from_millis(25));
            loop {
                if button.is_low() {
                    pressed.get_or_insert_with(Instant::now);
                } else if let Some(since) = pressed.take() {
                    if since.elapsed() >= Duration::from_secs(6) {
                        *clear_wifi.borrow_mut() = true;
                    } else if since.elapsed() >= Duration::from_millis(50) {
                        let mut light = light.borrow_mut();
                        light.on = !light.on;
                    }
                }
                let requested = *light.borrow();
                if requested != commanded || sweep.is_active() || retry_frame {
                    let now_ms = Instant::now().as_millis();
                    let count = requested.led_count();
                    if count != commanded.led_count() || count != displayed_count {
                        sweep.cancel();
                    } else if requested != commanded
                        && requested.visible_color_and_brightness()
                            != commanded.visible_color_and_brightness()
                    {
                        sweep.start(&displayed[..count], now_ms);
                    }
                    if requested != commanded {
                        commanded = requested;
                        target = requested.wire_pixel().0;
                    }
                    let pixels = &mut next_frame[..count];
                    sweep.render(now_ms, target, pixels);
                    let channels = cap_frame(pixels, requested.frame_channel_budget());
                    if count != displayed_count || pixels != &displayed[..count] {
                        // Include the old tail once so removed LEDs latch black.
                        let data = fill_frame(&mut frame, pixels, displayed_count);
                        retry_frame = spi.write_async(data).await.is_err();
                        if !retry_frame {
                            displayed[..count].copy_from_slice(pixels);
                            displayed_count = count;
                            displayed_current_ma.set(requested.frame_current_ma(channels));
                        }
                    } else {
                        retry_frame = false;
                    }
                }
                ticker.next().await;
            }
        },
    )
    .await;
    unreachable!()
}

async fn recover_without_wifi(
    button: Input<'_>,
    store: &mut Store,
    settings: &settings::Settings,
    startup: Instant,
) -> ! {
    println!(
        "Press EN to retry Wi-Fi initialization, or hold BOOT for six seconds and release to clear saved Wi-Fi."
    );
    let mut confirmation = update::BootConfirmation::new(startup);
    let mut pressed = None;
    let mut ticker = Ticker::every(Duration::from_millis(25));
    loop {
        confirmation.poll(store, false);
        if button.is_low() {
            pressed.get_or_insert_with(Instant::now);
        } else if pressed
            .take()
            .is_some_and(|since| since.elapsed() >= Duration::from_secs(6))
        {
            match store.clear_wifi(settings) {
                Ok(()) => esp_hal::system::software_reset(),
                Err(error) => println!("Could not clear Wi-Fi settings: {error:?}"),
            }
        }
        ticker.next().await;
    }
}

fn fill_frame<'a>(
    frame: &'a mut [u8; FRAME_SIZE],
    pixels: &[Pixel],
    previous_count: usize,
) -> &'a [u8] {
    // Four SPI clocks per LED bit: 0 = 0.3125 us high, 1 = 0.625 us high.
    const SYMBOLS: [u8; 4] = [0x88, 0x8c, 0xc8, 0xcc];
    let active_end = pixels.len() * BYTES_PER_PIXEL;
    let data_end = pixels.len().max(previous_count) * BYTES_PER_PIXEL;
    for (encoded, pixel) in frame[..active_end]
        .chunks_exact_mut(BYTES_PER_PIXEL)
        .zip(pixels)
    {
        for (color, &channel) in encoded.chunks_exact_mut(4).zip(pixel) {
            for (byte, shift) in color.iter_mut().zip([6, 4, 2, 0]) {
                *byte = SYMBOLS[usize::from((channel >> shift) & 3)];
            }
        }
    }
    frame[active_end..data_end].fill(0x88);
    let end = data_end + LATCH_BYTES;
    frame[data_end..end].fill(0); // 160 µs reset and latch.
    &frame[..end]
}

fn station(credentials: &Credentials) -> Config {
    Config::Station(
        StationConfig::default()
            .with_ssid(credentials.ssid.as_str())
            .with_password(credentials.password.as_str().into()),
    )
}

fn access_point(ssid: &str) -> Config {
    Config::AccessPoint(
        AccessPointConfig::default()
            .with_ssid(ssid)
            .with_auth_method(AuthenticationMethod::Wpa2Personal)
            .with_password("12345678".into()),
    )
}

async fn join_station(wifi: &mut WifiController<'_>, stack: Stack<'_>) {
    loop {
        if !wifi.is_connected() {
            let _ = with_timeout(Duration::from_secs(15), wifi.connect_async()).await;
        }
        if wifi.is_connected() {
            if with_timeout(Duration::from_secs(15), stack.wait_config_up())
                .await
                .is_ok()
                && wifi.is_connected()
            {
                return;
            }
            let _ = with_timeout(Duration::from_secs(3), wifi.disconnect_async()).await;
        }
        Timer::after_secs(3).await;
    }
}

#[embassy_executor::task]
async fn net_task(mut runner: Runner<'static, Interface<'static>>) {
    runner.run().await;
}

#[embassy_executor::task]
async fn dhcp_task(stack: Stack<'static>) {
    use edge_dhcp::{
        io,
        server::{Server, ServerOptions},
    };
    use edge_nal::UdpBind;
    use edge_nal_embassy::{Udp, UdpBuffers};

    let buffers = UdpBuffers::<1, 1536, 1536, 4>::new();
    let udp = Udp::new(stack, &buffers);
    let mut socket = udp
        .bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, io::DEFAULT_SERVER_PORT).into())
        .await
        .unwrap();
    let mut packet = [0; 1500];
    loop {
        let _ = io::server::run(
            &mut Server::<_, 16>::new_with_et(AP_IP),
            &ServerOptions::new(AP_IP, None),
            &mut socket,
            &mut packet,
        )
        .await;
        Timer::after_millis(300).await;
    }
}

#[embassy_executor::task]
async fn ssdp_task(stack: Stack<'static>, bridge: Bridge) {
    let (mut rx_meta, mut tx_meta) = ([PacketMetadata::EMPTY; 3], [PacketMetadata::EMPTY; 3]);
    let (mut rx, mut tx) = ([0; 2048], [0; 2048]);
    let mut udp = UdpSocket::new(stack, &mut rx_meta, &mut rx, &mut tx_meta, &mut tx);
    udp.bind(1900).unwrap();
    stack.join_multicast_group(SSDP).unwrap();
    let mut packet = [0; 1024];
    loop {
        if let Ok((count, remote)) = udp.recv_from(&mut packet).await {
            if let Some(ip) = stack.config_v4() {
                if let Some(reply) =
                    bridge.discovery_response(&packet[..count], ip.address.address())
                {
                    // RX metadata carries the multicast destination as local_address.
                    // Reply to the sender and let the stack use our station IP.
                    let _ = udp.send_to(reply.as_bytes(), remote.endpoint).await;
                }
            }
        }
    }
}
