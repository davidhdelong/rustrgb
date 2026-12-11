#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use core::{
    cell::{Cell, RefCell},
    net::{Ipv4Addr, SocketAddrV4},
};

use embassy_executor::Spawner;
use embassy_futures::{
    join::join4,
    select::{Either3, select, select3},
};
use embassy_net::{
    Config as NetConfig, Ipv4Cidr, Runner, Stack, StackResources, StaticConfigV4,
    udp::{PacketMetadata, UdpSocket},
};
use embassy_time::{Duration, Instant, Ticker, Timer, with_timeout};
use esp_backtrace as _;
use esp_hal::{
    Blocking,
    clock::CpuClock,
    dma::DmaTxBuf,
    efuse,
    gpio::{Input, InputConfig, Pull},
    interrupt::software::SoftwareInterruptControl,
    ram,
    rng::Rng,
    spi::{
        Error as SpiError,
        master::{Config as SpiConfig, Spi, SpiDma},
    },
    time::Rate,
    timer::timg::TimerGroup,
};
use esp_println::println;
use esp_radio::wifi::{
    AuthenticationMethod, Config, ControllerConfig, Interface, PowerSaveMode, WifiController,
    WifiError, ap::AccessPointConfig, sta::StationConfig,
};
use esp_storage::FlashStorage;
use static_cell::StaticCell;

mod animation;
mod capture;
mod http_origin;
mod hue;
mod light;
mod ota_metadata;
mod settings;
mod update;
mod web;
mod web_ui;
mod white_temperature;

use animation::{
    BYTES_PER_PIXEL, LATCH_BYTES, LED_SPI_KHZ, MAX_80_FPS_PIXELS, PWM_SUBSTEPS, Pixel, Sweep,
    cap_frame, dither_frame, frame_interval_us, uses_80_fps, wire_time_us,
};
use capture::Capture;
use hue::Bridge;
use light::{LEGACY_MAX_PIXELS, Light, MAX_PIXELS};
use settings::{Credentials, SaveError, Store};

pub const NAME: &str = match option_env!("RUSTRGB_NAME") {
    Some(name) => name,
    None => "WLED Solid",
};
pub const PIXELS: usize = 270;
const AP_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 4, 1);
const FRAME_SIZE: usize = LEGACY_MAX_PIXELS * BYTES_PER_PIXEL + LATCH_BYTES;
const LED_FRAME_TIMEOUT: Duration = Duration::from_millis(100);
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
    let tx = esp_hal::dma_tx_buffer!(FRAME_SIZE).unwrap();
    let spi = Spi::new(
        p.SPI2,
        SpiConfig::default().with_frequency(Rate::from_khz(LED_SPI_KHZ)),
    )
    .unwrap()
    .with_mosi(p.GPIO16)
    .with_dma(p.DMA_SPI2);
    let output = (spi, tx);
    let mut displayed = [[0; 4]; MAX_PIXELS];

    let (mut store, mut settings) = Store::open(FlashStorage::new(p.FLASH));
    let rng = Rng::new();
    let bridge = Bridge::new(efuse::base_mac_address().as_bytes().try_into().unwrap());
    let ap_ssid = format!("WLED-Solid-{}", &bridge.mac[6..]);
    let mut wifi_status = match (settings.wifi_trial_incomplete, settings.wifi.is_some()) {
        (true, true) => "The last Wi-Fi change did not complete. Using the previous network.",
        (true, false) => {
            "The last Wi-Fi change did not complete. Enter your network details again."
        }
        (false, _) => "",
    };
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
        let fallback = if !matches!(
            with_timeout(Duration::from_secs(40), join_station(&mut wifi, stack)).await,
            Ok(Ok(()))
        ) {
            // The trial was removed from flash before connecting. Restart the radio
            // with the saved network in case the timed-out join is still in progress.
            println!("The Wi-Fi trial did not complete; restarting with the saved settings.");
            esp_hal::system::software_reset();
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
    initial_light.set_pixel_current_ma(settings.pixel_current_ma);
    initial_light.set_white_temperature_kelvin(settings.white_temperature_kelvin);
    let light = RefCell::new(initial_light);
    let displayed_current_ma = Cell::new(initial_light.frame_current_ma(0));
    let animation_80_fps = Cell::new(settings.animation_80_fps);
    let capture = RefCell::new(Capture::new(settings.capture_enabled));
    println!("{NAME} firmware {}", env!("CARGO_PKG_VERSION"));
    println!("Firmware update key: {}", settings.update_key);
    if setup {
        spawner.spawn(dhcp_task(stack).unwrap());
        println!("Wi-Fi setup: join {ap_ssid} with password 12345678 and visit http://{AP_IP}/");
    }
    let mut pressed = None;
    let clear_wifi = RefCell::new(false);
    join4(
        async {
            if setup {
                core::future::pending::<()>().await;
            } else {
                loop {
                    if join_station(&mut wifi, stack).await.is_err() {
                        println!("Wi-Fi driver did not recover; restarting");
                        esp_hal::system::software_reset();
                    }
                    if let Some(ip) = stack.config_v4() {
                        println!("{NAME} ready at http://{}/", ip.address.address());
                    }
                    match select3(
                        wifi.wait_for_disconnect_async(),
                        stack.wait_config_down(),
                        serve_discovery(stack, &bridge),
                    )
                    .await
                    {
                        Either3::First(Ok(info)) => {
                            println!("Wi-Fi disconnected: {:?} (RSSI {})", info.reason, info.rssi);
                        }
                        Either3::First(Err(error)) => println!("Wi-Fi link lost: {error:?}"),
                        Either3::Second(()) => println!("Wi-Fi lost its IPv4 configuration"),
                        Either3::Third(_) => unreachable!(),
                    }
                    if let Err(error) = stack.leave_multicast_group(SSDP) {
                        println!("Could not leave Alexa discovery group: {error:?}");
                    }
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
            &animation_80_fps,
            &capture,
        ),
        async {
            if setup {
                core::future::pending::<()>().await;
            } else {
                loop {
                    stack.wait_config_up().await;
                    select3(
                        stack.wait_link_down(),
                        stack.wait_config_down(),
                        receive_capture(stack, &light, &capture),
                    )
                    .await;
                    capture.borrow_mut().clear();
                }
            }
        },
        async {
            let mut sweep = Sweep::new();
            // Also clear pixels beyond the new limit after upgrading older installations.
            let mut displayed_count = LEGACY_MAX_PIXELS;
            let mut commanded = initial_light;
            let mut target = initial_light.wire_pixel().0;
            let mut fine_target = [0; 4];
            let mut dithering = false;
            let mut next_frame = [[0; 4]; MAX_PIXELS];
            let mut fine_frame = [[0; 4]; MAX_80_FPS_PIXELS];
            let mut retry_frame = true;
            let mut capture_revision = None;
            let mut output = output;
            loop {
                let frame_start = Instant::now();
                if button.is_low() {
                    pressed.get_or_insert(frame_start);
                } else if let Some(since) = pressed.take() {
                    if since.elapsed() >= Duration::from_secs(6) {
                        *clear_wifi.borrow_mut() = true;
                    } else if since.elapsed() >= Duration::from_millis(50) {
                        let mut light = light.borrow_mut();
                        light.toggle_power();
                    }
                }
                let requested = *light.borrow();
                let count = requested.led_count();
                let frame_bytes = count.max(displayed_count) * BYTES_PER_PIXEL + LATCH_BYTES;
                let fast = uses_80_fps(count, animation_80_fps.get());
                let changed = requested != commanded;
                let now_ms = frame_start.as_millis();
                let live = requested
                    .effective_on()
                    .then(|| capture.borrow().revision(now_ms, count))
                    .flatten();
                if changed
                    || fast != dithering
                    || live != capture_revision
                    || sweep.is_active()
                    || retry_frame
                {
                    if live.is_some()
                        || capture_revision.is_some()
                        || count != commanded.led_count()
                        || count != displayed_count
                    {
                        sweep.cancel();
                    } else if requested.effective_on() && !commanded.effective_on() {
                        sweep.start_power_on(&displayed[..count], now_ms);
                    } else if changed
                        && !(requested.effective_on() && sweep.can_update_power_on_target(now_ms))
                    {
                        let visible_change = if fast {
                            requested.visible_color_and_brightness::<PWM_SUBSTEPS>()
                                != commanded.visible_color_and_brightness::<PWM_SUBSTEPS>()
                        } else {
                            requested.visible_color_and_brightness::<1>()
                                != commanded.visible_color_and_brightness::<1>()
                        };
                        if visible_change {
                            sweep.start(&displayed[..count], now_ms);
                        }
                    }
                    if changed || fast != dithering {
                        commanded = requested;
                        dithering = fast;
                        if fast {
                            fine_target = requested.fine_wire_pixel();
                        } else {
                            target = requested.wire_pixel().0;
                        }
                    }
                    capture_revision = live;
                    let pixels = &mut next_frame[..count];
                    let budget = requested.frame_channel_budget();
                    let channels = if live.is_some() {
                        capture
                            .borrow()
                            .render(requested.effective_brightness(), pixels);
                        cap_frame(pixels, budget)
                    } else if fast {
                        let samples = &mut fine_frame[..count];
                        sweep.render_fine(now_ms, fine_target, samples);
                        dither_frame(samples, pixels, budget)
                    } else {
                        sweep.render(now_ms, target, pixels);
                        cap_frame(pixels, budget)
                    };
                    if retry_frame || count != displayed_count || pixels != &displayed[..count] {
                        // Include the old tail once so removed LEDs latch black.
                        let (returned, result) = send_frame(output, pixels, displayed_count).await;
                        output = returned;
                        match result {
                            Ok(()) => {
                                retry_frame = false;
                                displayed[..count].copy_from_slice(pixels);
                                displayed_count = count;
                                displayed_current_ma.set(requested.frame_current_ma(channels));
                            }
                            Err(error) => {
                                if !retry_frame {
                                    println!("Could not start LED DMA transfer: {error:?}");
                                }
                                retry_frame = true;
                            }
                        }
                    } else {
                        // A changed current model can change the estimate without changing the pixels.
                        displayed_current_ma.set(requested.frame_current_ma(channels));
                    }
                }
                let interval = Duration::from_micros(frame_interval_us(frame_bytes, fast));
                Timer::at(frame_start + interval).await;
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

type StripOutput<'a> = (SpiDma<'a, Blocking>, DmaTxBuf);

async fn send_frame<'a>(
    (spi, mut tx): StripOutput<'a>,
    pixels: &[Pixel],
    previous_count: usize,
) -> (StripOutput<'a>, Result<(), SpiError>) {
    let bytes = fill_frame(tx.as_mut_slice(), pixels, previous_count);
    tx.set_length(bytes);
    let transfer = match spi.write(bytes, tx) {
        Ok(transfer) => transfer,
        Err((error, spi, tx)) => return ((spi, tx), Err(error)),
    };

    // Let DMA run without waiting for a completion interrupt. Check the SPI hardware
    // after the expected wire time and keep the transfer owned until it completes.
    let deadline = Instant::now() + LED_FRAME_TIMEOUT;
    Timer::after_micros(wire_time_us(bytes)).await;
    while !transfer.is_done() {
        if Instant::now() >= deadline {
            println!("LED DMA transfer did not complete; restarting");
            // Reset while the transfer still owns the DMA buffer. Dropping a stuck
            // transfer would make the driver block while it waits for SPI to go idle.
            esp_hal::system::software_reset();
        }
        Timer::after_micros(250).await;
    }
    (transfer.wait(), Ok(()))
}

fn fill_frame(frame: &mut [u8], pixels: &[Pixel], previous_count: usize) -> usize {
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
    end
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

async fn join_station(wifi: &mut WifiController<'_>, stack: Stack<'_>) -> Result<(), ()> {
    let mut driver_failures = 0;
    loop {
        if !wifi.is_connected() {
            match with_timeout(Duration::from_secs(15), wifi.connect_async()).await {
                Ok(Ok(_)) => {}
                Ok(Err(WifiError::Disconnected(info))) => {
                    println!(
                        "Wi-Fi association failed: {:?} (RSSI {})",
                        info.reason, info.rssi
                    );
                    driver_failures = 0;
                }
                Ok(Err(error)) => {
                    println!("Wi-Fi connect command failed: {error:?}");
                    driver_failures += 1;
                }
                Err(_) => {
                    println!("Wi-Fi connect command timed out");
                    driver_failures += 1;
                }
            }
        }
        if wifi.is_connected() {
            let ready = async {
                stack.wait_link_up().await;
                stack.wait_config_up().await;
            };
            if with_timeout(
                Duration::from_secs(15),
                select(wifi.wait_for_disconnect_async(), ready),
            )
            .await
            .is_ok_and(|outcome| matches!(outcome, embassy_futures::select::Either::Second(())))
                && wifi.is_connected()
                && stack.is_link_up()
            {
                return Ok(());
            }

            if wifi.is_connected() {
                println!("Wi-Fi has no IPv4 address; reconnecting");
                match with_timeout(Duration::from_secs(3), wifi.disconnect_async()).await {
                    Ok(Ok(_) | Err(WifiError::NotConnected)) => driver_failures = 0,
                    Ok(Err(error)) => {
                        println!("Wi-Fi disconnect command failed: {error:?}");
                        driver_failures += 1;
                    }
                    Err(_) => {
                        println!("Wi-Fi disconnect command timed out");
                        driver_failures += 1;
                    }
                }
            }
        }
        // Ordinary association failures can continue indefinitely with the saved
        // network. A stalled driver needs a fresh start to clear in-flight commands.
        if driver_failures >= 3 {
            return Err(());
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

async fn receive_capture(
    stack: Stack<'_>,
    light: &RefCell<Light>,
    capture: &RefCell<Capture>,
) -> ! {
    use capture::{MAX_DATAGRAM, PORT};

    let mut rx_meta = [PacketMetadata::EMPTY; 2];
    let mut tx_meta = [];
    let mut rx = [0; 2 * MAX_DATAGRAM];
    let mut packet = [0; MAX_DATAGRAM];
    let mut udp = UdpSocket::new(stack, &mut rx_meta, &mut rx, &mut tx_meta, &mut []);
    while udp.bind(PORT).is_err() {
        Timer::after_secs(2).await;
    }
    loop {
        if let Ok((len, remote)) = udp.recv_from(&mut packet).await {
            capture.borrow_mut().receive(
                &packet[..len],
                core::net::SocketAddr::new(remote.endpoint.addr.into(), remote.endpoint.port),
                Instant::now().as_millis(),
                light.borrow().led_count(),
            );
        }
    }
}

async fn serve_discovery(stack: Stack<'_>, bridge: &Bridge) -> ! {
    let (mut rx_meta, mut tx_meta) = ([PacketMetadata::EMPTY; 3], [PacketMetadata::EMPTY; 3]);
    let (mut rx, mut tx) = ([0; 2048], [0; 2048]);
    let mut udp = UdpSocket::new(stack, &mut rx_meta, &mut rx, &mut tx_meta, &mut tx);
    while let Err(error) = udp.bind(1900) {
        println!("Could not bind Alexa discovery socket: {error:?}");
        Timer::after_secs(2).await;
    }
    while let Err(error) = stack.join_multicast_group(SSDP) {
        println!("Could not join Alexa discovery group: {error:?}");
        Timer::after_secs(2).await;
    }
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
