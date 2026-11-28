use alloc::string::{String, ToString};

use crc::{CRC_32_ISO_HDLC, Crc};
use embedded_storage::nor_flash::{NorFlash, ReadNorFlash};
use esp_storage::FlashStorage;
use serde::{Deserialize, Serialize};

use crate::{
    NAME, PIXELS,
    light::{MAX_CURRENT_LIMIT_MA, MAX_PIXELS, default_current_limit_ma},
};

const SETTINGS_START: u32 = 0x392000;
const SECTOR: u32 = 4096;
const RECORD: usize = 1024;
const MAGIC: &[u8; 4] = b"WLS2";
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

pub struct Store {
    pub flash: FlashStorage<'static>,
    sequence: u32,
}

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
