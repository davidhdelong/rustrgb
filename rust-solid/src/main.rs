#[cfg(target_os = "espidf")]
mod device;
#[cfg(target_os = "espidf")]
mod web;

#[cfg(target_os = "espidf")]
fn main() {
    esp_idf_svc::sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    if let Err(error) = device::run() {
        log::error!("Controller initialization failed: {error:#}");
        std::thread::sleep(std::time::Duration::from_secs(3));
        unsafe { esp_idf_svc::sys::esp_restart() };
    }
}

#[cfg(not(target_os = "espidf"))]
fn main() {
    eprintln!("Build for xtensa-esp32-espidf to run on the controller.");
}
