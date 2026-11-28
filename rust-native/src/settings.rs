use alloc::string::{String, ToString};

#[cfg(target_os = "none")]
use crc::{CRC_32_ISO_HDLC, Crc};
#[cfg(target_os = "none")]
use embedded_storage::nor_flash::{NorFlash, ReadNorFlash};
#[cfg(target_os = "none")]
use esp_storage::FlashStorage;
use serde::{Deserialize, Serialize};

use crate::light::default_current_limit_ma;
#[cfg(target_os = "none")]
use crate::light::{MAX_CURRENT_LIMIT_MA, MAX_PIXELS};
use crate::{NAME, PIXELS};

#[cfg(target_os = "none")]
const SETTINGS_START: u32 = 0x392000;
#[cfg(target_os = "none")]
const SECTOR: u32 = 4096;
#[cfg(target_os = "none")]
const RECORD: usize = 1024;
#[cfg(target_os = "none")]
const MAGIC: &[u8; 4] = b"WLS2";
#[cfg(target_os = "none")]
const CRC: Crc<u32> = Crc::<u32>::new(&CRC_32_ISO_HDLC);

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
    pub alexa_name: String,
    pub update_key: String,
    #[serde(default = "default_led_count")]
    pub led_count: usize,
    #[serde(default = "default_current_limit_ma")]
    pub current_limit_ma: u32,
}

const fn default_led_count() -> usize {
    PIXELS
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            wifi: None,
            pending: None,
            alexa_name: NAME.to_string(),
            update_key: String::new(),
            led_count: default_led_count(),
            current_limit_ma: default_current_limit_ma(),
        }
    }
}

impl Settings {
    pub fn begin_wifi_trial(
        &mut self,
        save: impl FnOnce(&Self) -> Result<(), ()>,
    ) -> Result<Option<Credentials>, ()> {
        let pending = self.pending.take();
        if pending.is_some() {
            // Persist the fallback before attempting a network that may fail or lose power.
            save(self)?;
        }
        Ok(pending)
    }

    pub fn commit_wifi_trial(
        &mut self,
        candidate: Credentials,
        save: impl FnOnce(&Self) -> Result<(), ()>,
    ) -> Result<(), ()> {
        let mut connected = self.clone();
        connected.wifi = Some(candidate);
        save(&connected)?;
        *self = connected;
        Ok(())
    }
}

#[cfg(target_os = "none")]
pub struct Store {
    pub flash: FlashStorage<'static>,
    sequence: u32,
}

#[cfg(target_os = "none")]
impl Store {
    pub fn open(flash: FlashStorage<'static>) -> (Self, Settings) {
        let mut store = Self { flash, sequence: 0 };
        let saved = [SETTINGS_START, SETTINGS_START + SECTOR]
            .into_iter()
            .filter_map(|offset| store.read(offset))
            .max_by_key(|(sequence, _)| *sequence);
        if let Some((sequence, mut settings)) = saved {
            store.sequence = sequence;
            if !(1..=MAX_PIXELS).contains(&settings.led_count) {
                settings.led_count = default_led_count();
            }
            if !(1..=MAX_CURRENT_LIMIT_MA).contains(&settings.current_limit_ma) {
                settings.current_limit_ma = default_current_limit_ma();
            }
            (store, settings)
        } else {
            (store, Settings::default())
        }
    }

    fn read(&mut self, offset: u32) -> Option<(u32, Settings)> {
        let mut data = [0; RECORD];
        self.flash.read(offset, &mut data).ok()?;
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

    pub fn save(&mut self, settings: &Settings) -> Result<(), ()> {
        let payload = serde_json::to_vec(settings).map_err(|_| ())?;
        if payload.len() > RECORD - 16 {
            return Err(());
        }
        let sequence = self.sequence.checked_add(1).ok_or(())?;
        let address = SETTINGS_START + sequence % 2 * SECTOR;
        let mut data = [0xff; RECORD];
        data[..4].copy_from_slice(MAGIC);
        data[4..8].copy_from_slice(&sequence.to_le_bytes());
        data[8..12].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        data[12..16].copy_from_slice(&CRC.checksum(&payload).to_le_bytes());
        data[16..16 + payload.len()].copy_from_slice(&payload);
        self.flash
            .erase(address, address + SECTOR)
            .map_err(|_| ())?;
        self.flash.write(address, &data).map_err(|_| ())?;
        if self
            .read(address)
            .is_none_or(|(actual, _)| actual != sequence)
        {
            return Err(());
        }
        self.sequence = sequence;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credentials(ssid: &str) -> Credentials {
        Credentials {
            ssid: ssid.into(),
            password: "test-password".into(),
        }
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
                Err(())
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
                .commit_wifi_trial(candidate.clone(), |_| Err(()))
                .is_err()
        );
        assert_eq!(settings.wifi.as_ref().unwrap().ssid, "saved");
        settings.commit_wifi_trial(candidate, |_| Ok(())).unwrap();
        assert_eq!(settings.wifi.as_ref().unwrap().ssid, "trial");
    }
}
