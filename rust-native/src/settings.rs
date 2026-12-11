use alloc::string::{String, ToString};

use crc::{CRC_32_ISO_HDLC, Crc};
use embedded_storage::nor_flash::NorFlash;

use serde::{Deserialize, Serialize};

use crate::light::{
    LEGACY_MAX_PIXELS, MAX_CURRENT_LIMIT_MA, MAX_PIXEL_CURRENT_MA, MAX_PIXELS,
    default_current_limit_ma, default_pixel_current_ma,
};
use crate::{NAME, PIXELS, white_temperature::valid_white_kelvin};

#[cfg(target_os = "none")]
pub type Store = SettingsStore<esp_storage::FlashStorage<'static>>;

const SETTINGS_START: u32 = 0x392000;
const SECTOR: u32 = 4096;
const RECORD: usize = 1024;
const MAGIC: &[u8; 4] = b"WLS2";
const CRC: Crc<u32> = Crc::<u32>::new(&CRC_32_ISO_HDLC);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveError {
    Failed,
    Unverified,
    ReloadRequired,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Credentials {
    pub ssid: String,
    pub password: String,
}

impl Credentials {
    pub fn valid(&self) -> bool {
        (1..=32).contains(&self.ssid.len())
            && !self.ssid.contains('\0')
            && !self.password.contains('\0')
            && ((8..=63).contains(&self.password.len())
                || (self.password.len() == 64
                    && self.password.bytes().all(|b| b.is_ascii_hexdigit())))
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Settings {
    pub wifi: Option<Credentials>,
    pub pending: Option<Credentials>,
    #[serde(default)]
    pub wifi_trial_incomplete: bool,
    pub alexa_name: String,
    pub update_key: String,
    #[serde(default = "default_led_count")]
    pub led_count: usize,
    #[serde(default = "default_current_limit_ma")]
    pub current_limit_ma: u32,
    #[serde(default = "default_pixel_current_ma")]
    pub pixel_current_ma: u32,
    #[serde(default)]
    pub white_temperature_kelvin: Option<u16>,
    #[serde(default)]
    pub animation_80_fps: bool,
    #[serde(default)]
    pub capture_enabled: bool,
}

const fn default_led_count() -> usize {
    PIXELS
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            wifi: None,
            pending: None,
            wifi_trial_incomplete: false,
            alexa_name: NAME.to_string(),
            update_key: String::new(),
            led_count: default_led_count(),
            current_limit_ma: default_current_limit_ma(),
            pixel_current_ma: default_pixel_current_ma(),
            white_temperature_kelvin: None,
            animation_80_fps: false,
            capture_enabled: false,
        }
    }
}

impl Settings {
    pub fn begin_wifi_trial(
        &mut self,
        save: impl FnOnce(&Self) -> Result<(), SaveError>,
    ) -> Result<Option<Credentials>, SaveError> {
        let pending = self.pending.take();
        if pending.is_some() {
            // Keep the fallback and its status if the trial ends before it is committed.
            let mut fallback = self.clone();
            fallback.wifi_trial_incomplete = true;
            save(&fallback)?;
            *self = fallback;
        }
        Ok(pending)
    }

    pub fn commit_wifi_trial(
        &mut self,
        candidate: Credentials,
        save: impl FnOnce(&Self) -> Result<(), SaveError>,
    ) -> Result<(), SaveError> {
        let mut connected = self.clone();
        connected.wifi = Some(candidate);
        connected.wifi_trial_incomplete = false;
        let result = save(&connected);
        if matches!(result, Ok(()) | Err(SaveError::Unverified)) {
            *self = connected;
        }
        result
    }
}

const SECTORS: [u32; 2] = [SETTINGS_START, SETTINGS_START + SECTOR];

pub struct SettingsStore<F> {
    pub flash: F,
    sequence: u32,
    reads_incomplete: bool,
}

impl<F: NorFlash> SettingsStore<F> {
    pub fn open(flash: F) -> (Self, Settings) {
        let mut store = Self {
            flash,
            sequence: 0,
            reads_incomplete: false,
        };
        let copies = SECTORS.map(|offset| store.read(offset));
        store.reads_incomplete = copies.iter().any(Result::is_err);
        let saved = copies
            .into_iter()
            .filter_map(|record| record.ok().flatten())
            .max_by_key(|(sequence, _)| *sequence);
        if let Some((sequence, mut settings)) = saved {
            store.sequence = sequence;
            settings.led_count = match settings.led_count {
                1..=LEGACY_MAX_PIXELS => settings.led_count.min(MAX_PIXELS),
                _ => default_led_count(),
            };
            if !(1..=MAX_CURRENT_LIMIT_MA).contains(&settings.current_limit_ma) {
                settings.current_limit_ma = default_current_limit_ma();
            }
            if !(1..=MAX_PIXEL_CURRENT_MA).contains(&settings.pixel_current_ma) {
                settings.pixel_current_ma = default_pixel_current_ma();
            }
            settings.white_temperature_kelvin = settings
                .white_temperature_kelvin
                .filter(|&kelvin| valid_white_kelvin(kelvin));
            (store, settings)
        } else {
            (store, Settings::default())
        }
    }

    fn read_sector(&mut self, address: u32) -> Result<[u8; RECORD], SaveError> {
        let mut data = [0; RECORD];
        for _ in 0..3 {
            if self.flash.read(address, &mut data).is_ok() {
                return Ok(data);
            }
        }
        Err(SaveError::Failed)
    }

    fn read(&mut self, offset: u32) -> Result<Option<(u32, Settings)>, SaveError> {
        let data = self.read_sector(offset)?;
        Ok(Self::decode_record(&data))
    }

    fn decode_record(data: &[u8; RECORD]) -> Option<(u32, Settings)> {
        if data.get(..4)? != MAGIC {
            return None;
        }
        let sequence = u32::from_le_bytes(data[4..8].try_into().ok()?);
        let len = u32::from_le_bytes(data[8..12].try_into().ok()?) as usize;
        let digest = u32::from_le_bytes(data[12..16].try_into().ok()?);
        let payload = data.get(16..16usize.checked_add(len)?)?;
        (digest == CRC.checksum(payload))
            .then(|| {
                serde_json::from_slice(payload)
                    .ok()
                    .map(|settings| (sequence, settings))
            })
            .flatten()
    }

    pub fn clear_wifi(&mut self, settings: &Settings) -> Result<(), SaveError> {
        let mut cleared = settings.clone();
        cleared.wifi = None;
        cleared.pending = None;
        cleared.wifi_trial_incomplete = false;
        self.save(&cleared)
    }

    pub fn save(&mut self, settings: &Settings) -> Result<(), SaveError> {
        if self.reads_incomplete {
            // A copy that could not be read at boot may hold settings newer than the ones in RAM.
            for offset in SECTORS {
                if self
                    .read(offset)?
                    .is_some_and(|(seq, _)| seq > self.sequence)
                {
                    return Err(SaveError::ReloadRequired);
                }
            }
            self.reads_incomplete = false;
        }
        let payload = serde_json::to_vec(settings).map_err(|_| SaveError::Failed)?;
        if payload.len() > RECORD - 16 {
            return Err(SaveError::Failed);
        }
        let sequence = self.sequence.checked_add(1).ok_or(SaveError::Failed)?;
        let address = SETTINGS_START + sequence % 2 * SECTOR;
        let mut data = [0xff; RECORD];
        data[4..8].copy_from_slice(&sequence.to_le_bytes());
        data[8..12].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        data[12..16].copy_from_slice(&CRC.checksum(&payload).to_le_bytes());
        data[16..16 + payload.len()].copy_from_slice(&payload);
        self.flash
            .erase(address, address + SECTOR)
            .map_err(|_| SaveError::Failed)?;

        // The boot reader ignores this sector until the verified record gets its magic marker.
        self.flash
            .write(address + 4, &data[4..])
            .map_err(|_| SaveError::Failed)?;
        if self.read_sector(address)? != data {
            return Err(SaveError::Failed);
        }
        if self.flash.write(address, MAGIC).is_err() {
            data[..4].copy_from_slice(MAGIC);
            if self.read_sector(address) != Ok(data) {
                return match self.flash.erase(address, address + SECTOR) {
                    Ok(()) => Err(SaveError::Failed),
                    Err(_) => Err(SaveError::Unverified),
                };
            }
        }
        self.sequence = sequence;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use embedded_storage::nor_flash::{ErrorType, NorFlashErrorKind, ReadNorFlash};

    struct Flash {
        sectors: [[u8; RECORD]; 2],
        read_failures: u8,
        fail_reads_after_staging: u8,
        fail_after_marker: bool,
        fail_to_check_marker: bool,
        block_erase: bool,
    }

    impl Flash {
        fn new() -> Self {
            Self {
                sectors: [[0xff; RECORD]; 2],
                read_failures: 0,
                fail_reads_after_staging: 0,
                fail_after_marker: false,
                fail_to_check_marker: false,
                block_erase: false,
            }
        }

        fn address(offset: u32) -> (usize, usize) {
            let offset = offset - SETTINGS_START;
            ((offset / SECTOR) as usize, (offset % SECTOR) as usize)
        }
    }

    impl ErrorType for Flash {
        type Error = NorFlashErrorKind;
    }

    impl ReadNorFlash for Flash {
        const READ_SIZE: usize = 4;

        fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Self::Error> {
            if self.read_failures > 0 {
                self.read_failures -= 1;
                return Err(NorFlashErrorKind::Other);
            }
            let (sector, start) = Self::address(offset);
            bytes.copy_from_slice(&self.sectors[sector][start..start + bytes.len()]);
            Ok(())
        }

        fn capacity(&self) -> usize {
            (SETTINGS_START + 2 * SECTOR) as usize
        }
    }

    impl NorFlash for Flash {
        const WRITE_SIZE: usize = 4;
        const ERASE_SIZE: usize = SECTOR as usize;

        fn erase(&mut self, from: u32, to: u32) -> Result<(), Self::Error> {
            assert_eq!(to - from, SECTOR);
            if self.block_erase {
                return Err(NorFlashErrorKind::Other);
            }
            let (sector, _) = Self::address(from);
            self.sectors[sector].fill(0xff);
            Ok(())
        }

        fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Self::Error> {
            let (sector, start) = Self::address(offset);
            let range = &mut self.sectors[sector][start..start + bytes.len()];
            assert!(range.iter().all(|&byte| byte == 0xff));
            range.copy_from_slice(bytes);
            if start == MAGIC.len() {
                self.read_failures = self.fail_reads_after_staging;
            } else if self.fail_after_marker {
                if self.fail_to_check_marker {
                    self.read_failures = 3;
                    self.block_erase = true;
                }
                return Err(NorFlashErrorKind::Other);
            }
            Ok(())
        }
    }

    fn credentials(ssid: &str) -> Credentials {
        Credentials {
            ssid: ssid.into(),
            password: "test-password".into(),
        }
    }

    #[test]
    fn clearing_wifi_preserves_other_settings() {
        let (mut store, _) = SettingsStore::open(Flash::new());
        let settings = Settings {
            wifi: Some(credentials("Saved")),
            pending: Some(credentials("Trial")),
            wifi_trial_incomplete: false,
            alexa_name: "TV".into(),
            update_key: "test-key".into(),
            led_count: 120,
            current_limit_ma: 1_000,
            pixel_current_ma: 80,
            white_temperature_kelvin: Some(4_000),
            animation_80_fps: true,
            capture_enabled: true,
        };
        store.save(&settings).unwrap();
        store.clear_wifi(&settings).unwrap();
        let (_, loaded) = SettingsStore::open(store.flash);
        assert!(loaded.wifi.is_none() && loaded.pending.is_none());
        assert_eq!(loaded.alexa_name, settings.alexa_name);
        assert_eq!(loaded.update_key, settings.update_key);
        assert_eq!(loaded.led_count, settings.led_count);
        assert_eq!(loaded.current_limit_ma, settings.current_limit_ma);
        assert_eq!(loaded.pixel_current_ma, settings.pixel_current_ma);
        assert!(loaded.animation_80_fps);
        assert!(loaded.capture_enabled);
        assert_eq!(
            loaded.white_temperature_kelvin,
            settings.white_temperature_kelvin
        );
    }

    #[test]
    fn boot_caps_legacy_led_counts_and_preserves_other_settings() {
        let (mut store, _) = SettingsStore::open(Flash::new());
        let mut settings = Settings {
            wifi: Some(credentials("Saved")),
            alexa_name: "TV".into(),
            ..Settings::default()
        };
        for (count, expected) in [
            (270, 270),
            (MAX_PIXELS, MAX_PIXELS),
            (MAX_PIXELS + 1, MAX_PIXELS),
            (LEGACY_MAX_PIXELS, MAX_PIXELS),
            (LEGACY_MAX_PIXELS + 1, default_led_count()),
            (0, default_led_count()),
        ] {
            settings.led_count = count;
            store.save(&settings).unwrap();
            let (reopened, loaded) = SettingsStore::open(store.flash);
            assert_eq!(loaded.led_count, expected);
            assert_eq!(loaded.alexa_name, "TV");
            assert_eq!(loaded.wifi.unwrap().ssid, "Saved");
            store = reopened;
        }
    }

    #[test]
    fn white_temperature_round_trips_and_old_rgb_profiles_are_ignored() {
        let old = br#"{"wifi":null,"pending":null,"alexa_name":"Test","update_key":"","color_calibration":"full_rgb","warm_color_calibration":true}"#;
        let mut settings: Settings = serde_json::from_slice(old).unwrap();
        assert_eq!(settings.alexa_name, "Test");
        assert_eq!(settings.white_temperature_kelvin, None);
        settings.white_temperature_kelvin = Some(4_500);

        let (mut store, _) = SettingsStore::open(Flash::new());
        store.save(&settings).unwrap();
        let (mut store, loaded) = SettingsStore::open(store.flash);
        assert_eq!(loaded.white_temperature_kelvin, Some(4_500));
        settings.white_temperature_kelvin = Some(10_001);
        store.save(&settings).unwrap();
        let (_, loaded) = SettingsStore::open(store.flash);
        assert_eq!(loaded.white_temperature_kelvin, None);
    }

    #[test]
    fn animation_frame_rate_defaults_to_sixty_and_persists_changes() {
        let legacy = br#"{"wifi":null,"pending":null,"alexa_name":"Test","update_key":""}"#;
        let mut settings: Settings = serde_json::from_slice(legacy).unwrap();
        assert!(!settings.animation_80_fps);
        assert!(!settings.capture_enabled);
        let (mut store, _) = SettingsStore::open(Flash::new());
        for enabled in [true, false] {
            settings.animation_80_fps = enabled;
            store.save(&settings).unwrap();
            let (reopened, reloaded) = SettingsStore::open(store.flash);
            assert_eq!(reloaded.animation_80_fps, enabled);
            store = reopened;
        }
    }

    #[test]
    fn pixel_current_keeps_the_old_default_and_round_trips_valid_settings() {
        let legacy = br#"{"wifi":null,"pending":null,"alexa_name":"Test","update_key":"","current_limit_ma":4000}"#;
        let mut settings: Settings = serde_json::from_slice(legacy).unwrap();
        assert_eq!(settings.pixel_current_ma, 55);
        let (mut store, _) = SettingsStore::open(Flash::new());
        for (saved, expected) in [
            (80, 80),
            (MAX_PIXEL_CURRENT_MA, MAX_PIXEL_CURRENT_MA),
            (0, 55),
            (MAX_PIXEL_CURRENT_MA + 1, 55),
        ] {
            settings.pixel_current_ma = saved;
            store.save(&settings).unwrap();
            let (reopened, reloaded) = SettingsStore::open(store.flash);
            assert_eq!(reloaded.pixel_current_ma, expected);
            assert_eq!(reloaded.current_limit_ma, 4_000);
            store = reopened;
        }
    }

    #[test]
    fn a_save_cannot_erase_a_valid_newer_record_that_was_unreadable_at_boot() {
        let (mut store, mut settings) = SettingsStore::open(Flash::new());
        settings.alexa_name = "Old".into();
        store.save(&settings).unwrap();
        settings.alexa_name = "New".into();
        store.save(&settings).unwrap();

        store.flash.read_failures = 3;
        let (mut store, mut stale) = SettingsStore::open(store.flash);
        assert_eq!(stale.alexa_name, "Old");
        stale.led_count = 42;
        assert_eq!(store.save(&stale), Err(SaveError::ReloadRequired));
        assert_eq!(store.save(&stale), Err(SaveError::ReloadRequired));

        let (mut store, mut latest) = SettingsStore::open(store.flash);
        assert_eq!(latest.alexa_name, "New");
        latest.led_count = 42;
        store.save(&latest).unwrap();
        let (_, saved) = SettingsStore::open(store.flash);
        assert_eq!(saved.alexa_name, "New");
        assert_eq!(saved.led_count, 42);
    }

    #[test]
    fn a_save_waits_for_unreadable_flash_and_proceeds_after_rechecking_an_empty_sector() {
        let (mut store, settings) = SettingsStore::open(Flash::new());
        store.save(&settings).unwrap();

        store.flash.read_failures = 6;
        let (mut store, mut settings) = SettingsStore::open(store.flash);
        settings.led_count = 42;
        assert_eq!(store.save(&settings), Err(SaveError::ReloadRequired));

        store.flash.read_failures = 3;
        let (mut store, mut settings) = SettingsStore::open(store.flash);
        store.flash.read_failures = 3;
        settings.led_count = 42;
        assert_eq!(store.save(&settings), Err(SaveError::Failed));
        store.save(&settings).unwrap();
        let (_, saved) = SettingsStore::open(store.flash);
        assert_eq!(saved.led_count, 42);
    }

    #[test]
    fn retries_transient_read_error_before_committing_settings() {
        let (mut store, mut settings) = SettingsStore::open(Flash::new());
        settings.wifi = Some(credentials("saved"));
        store.save(&settings).unwrap();
        store.flash.fail_reads_after_staging = 1;
        settings
            .commit_wifi_trial(credentials("trial"), |changed| store.save(changed))
            .unwrap();

        assert_eq!(settings.wifi.unwrap().ssid, "trial");
        let (_, reopened) = SettingsStore::open(store.flash);
        assert_eq!(reopened.wifi.unwrap().ssid, "trial");
    }

    #[test]
    fn unverifiable_staged_record_never_replaces_saved_credentials() {
        let (mut store, mut settings) = SettingsStore::open(Flash::new());
        settings.wifi = Some(credentials("saved"));
        store.save(&settings).unwrap();
        store.flash.fail_reads_after_staging = 3;
        assert_eq!(
            settings.commit_wifi_trial(credentials("trial"), |changed| store.save(changed)),
            Err(SaveError::Failed)
        );

        assert_eq!(settings.wifi.unwrap().ssid, "saved");
        let (_, reopened) = SettingsStore::open(store.flash);
        assert_eq!(reopened.wifi.unwrap().ssid, "saved");
    }

    #[test]
    fn completed_marker_write_is_recognized_even_if_flash_reports_error() {
        let (mut store, mut settings) = SettingsStore::open(Flash::new());
        settings.wifi = Some(credentials("saved"));
        store.save(&settings).unwrap();
        store.flash.fail_after_marker = true;
        settings
            .commit_wifi_trial(credentials("trial"), |changed| store.save(changed))
            .unwrap();

        assert_eq!(settings.wifi.unwrap().ssid, "trial");
        let (_, reopened) = SettingsStore::open(store.flash);
        assert_eq!(reopened.wifi.unwrap().ssid, "trial");
    }

    #[test]
    fn reports_uncertainty_if_marker_cannot_be_verified_or_removed() {
        let (mut store, mut settings) = SettingsStore::open(Flash::new());
        settings.wifi = Some(credentials("saved"));
        store.save(&settings).unwrap();
        store.flash.fail_after_marker = true;
        store.flash.fail_to_check_marker = true;
        assert_eq!(
            settings.commit_wifi_trial(credentials("trial"), |changed| store.save(changed)),
            Err(SaveError::Unverified)
        );
        assert_eq!(settings.wifi.unwrap().ssid, "trial");
    }

    #[test]
    fn failed_trial_preparation_keeps_the_saved_network_or_setup_mode() {
        for saved in [None, Some(credentials("saved"))] {
            let mut settings = Settings {
                wifi: saved,
                pending: Some(credentials("trial")),
                ..Settings::default()
            };
            let previous = settings.wifi.as_ref().map(|wifi| wifi.ssid.clone());
            let result = settings.begin_wifi_trial(|fallback| {
                assert!(fallback.pending.is_none());
                Err(SaveError::Failed)
            });
            assert!(result.is_err());
            assert!(settings.pending.is_none());
            assert_eq!(
                settings.wifi.as_ref().map(|wifi| wifi.ssid.clone()),
                previous
            );
        }
    }

    #[test]
    fn wifi_trial_status_survives_reboot_and_clears_after_success_or_reset() {
        for saved in [None, Some(credentials("saved"))] {
            let mut settings = Settings {
                wifi: saved,
                pending: Some(credentials("trial")),
                ..Settings::default()
            };
            let (mut store, _) = SettingsStore::open(Flash::new());
            let candidate = settings
                .begin_wifi_trial(|fallback| store.save(fallback))
                .unwrap()
                .unwrap();
            let (mut store, mut reopened) = SettingsStore::open(store.flash);
            assert!(reopened.wifi_trial_incomplete);
            assert!(reopened.pending.is_none());
            assert_eq!(
                reopened.wifi.as_ref().map(|wifi| wifi.ssid.as_str()),
                settings.wifi.as_ref().map(|wifi| wifi.ssid.as_str()),
            );

            reopened
                .commit_wifi_trial(candidate, |connected| store.save(connected))
                .unwrap();
            let (mut store, mut reopened) = SettingsStore::open(store.flash);
            assert!(!reopened.wifi_trial_incomplete);
            assert_eq!(reopened.wifi.as_ref().unwrap().ssid, "trial");

            reopened.pending = Some(credentials("another trial"));
            reopened
                .begin_wifi_trial(|fallback| store.save(fallback))
                .unwrap();
            store.clear_wifi(&reopened).unwrap();
            let (_, reopened) = SettingsStore::open(store.flash);
            assert!(!reopened.wifi_trial_incomplete);
            assert!(reopened.wifi.is_none());
        }
    }

    #[test]
    fn trial_replaces_the_saved_network_only_after_a_successful_save() {
        let mut settings = Settings {
            wifi: Some(credentials("saved")),
            pending: Some(credentials("trial")),
            ..Settings::default()
        };
        let candidate = settings
            .begin_wifi_trial(|fallback| {
                assert!(fallback.pending.is_none());
                assert_eq!(fallback.wifi.as_ref().unwrap().ssid, "saved");
                Ok(())
            })
            .unwrap()
            .unwrap();
        assert!(candidate.valid());
        assert!(
            settings
                .commit_wifi_trial(candidate.clone(), |_| Err(SaveError::Failed))
                .is_err()
        );
        assert_eq!(settings.wifi.as_ref().unwrap().ssid, "saved");
        settings.commit_wifi_trial(candidate, |_| Ok(())).unwrap();
        assert_eq!(settings.wifi.as_ref().unwrap().ssid, "trial");
    }
}
