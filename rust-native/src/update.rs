use alloc::format;

use core::cell::RefCell;

use embassy_time::{Duration, Instant};
use embedded_storage::nor_flash::NorFlash;
use esp_bootloader_esp_idf::partitions::{PARTITION_TABLE_MAX_LEN, read_partition_table};
use sha2::{Digest, Sha256};

use crate::{
    ota_metadata::{self, Confirmation, NEW, Record, VALID},
    settings::Store,
    web::Body,
};

const HEADER: usize = 288;
const SLOT_SIZE: usize = 0x1c0000;
const SLOT_START: [u32; 2] = [0x10000, 0x1d0000];
const APPLICATION_ERROR: &str = "Select a WLED Solid Rust OTA image.";

fn running_slot(store: &mut Store) -> Result<usize, ()> {
    let mut buffer = [0; PARTITION_TABLE_MAX_LEN];
    let table = read_partition_table(&mut store.flash, &mut buffer).map_err(|_| ())?;
    let offset = table
        .booted_partition()
        .map_err(|_| ())?
        .ok_or(())?
        .offset();
    SLOT_START
        .iter()
        .position(|address| *address == offset)
        .ok_or(())
}

fn confirmation(store: &mut Store) -> Result<Confirmation, ()> {
    let slot = running_slot(store)?;
    let records = ota_metadata::read_records(&mut store.flash)?;
    Ok(Confirmation::for_slot(records, slot))
}

pub struct BootConfirmation {
    work: Option<Confirmation>,
    startup: Instant,
    next_check: Instant,
}

impl BootConfirmation {
    pub fn new(startup: Instant) -> Self {
        Self {
            work: None,
            startup,
            next_check: startup,
        }
    }

    pub fn poll(&mut self, store: &mut Store, ready: bool) {
        if matches!(self.work, Some(Confirmation::Confirmed)) {
            return;
        }
        let now = Instant::now();
        if now >= self.next_check {
            self.next_check = now + Duration::from_secs(1);
            if self.work.is_none() {
                self.work = confirmation(store).ok();
            }
            if ready
                && self
                    .work
                    .is_some_and(|work| work.commit(&mut store.flash).is_ok())
            {
                self.work = Some(Confirmation::Confirmed);
            }
        }
        // An unreadable record leaves the boot state unknown. Keep retrying without resetting.
        if Confirmation::rollback_due(self.work, self.startup.elapsed().as_secs()) {
            esp_println::println!("Could not confirm firmware before the boot deadline");
            esp_hal::system::software_reset();
        }
    }
}

fn key_matches(input: &str, expected: &str) -> bool {
    input.len() == expected.len()
        && !input.is_empty()
        && input
            .bytes()
            .zip(expected.bytes())
            .fold(0, |diff, (a, b)| diff | (a ^ b))
            == 0
}

pub async fn receive(
    store: &RefCell<&mut Store>,
    expected_key: &str,
    content_type: Option<&str>,
    key: Option<&str>,
    body: &mut Body<'_, '_>,
) -> Result<(), &'static str> {
    let mut footer = None;
    let bad = "Incomplete firmware upload.";
    if let Some(boundary) =
        content_type.and_then(|s| s.strip_prefix("multipart/form-data; boundary="))
    {
        let boundary = boundary.trim_matches('"');
        if !(1..=72).contains(&boundary.len())
            || !boundary
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(bad);
        }
        let delimiter = format!("--{boundary}");
        if body.line().await.map_err(|_| bad)? != delimiter {
            return Err(bad);
        }
        let key_field = part(body).await?;
        if !key_field.contains("name=\"key\"") {
            return Err(bad);
        }
        let key = body.line().await.map_err(|_| bad)?;
        if !key_matches(&key, expected_key) {
            return Err("Incorrect firmware update key.");
        }
        if body.line().await.map_err(|_| bad)? != delimiter
            || !part(body).await?.contains("name=\"file\"")
        {
            return Err(bad);
        }
        footer = Some(format!("\r\n{delimiter}--\r\n"));
    } else if content_type != Some("application/octet-stream")
        || !key.is_some_and(|key| key_matches(key, expected_key))
    {
        return Err("Incorrect firmware update key.");
    }

    let size = body
        .remaining
        .checked_sub(footer.as_ref().map_or(0, |f| f.len()))
        .ok_or(bad)?;
    if !(HEADER + 32..=SLOT_SIZE).contains(&size) || size % 4 != 0 {
        return Err(APPLICATION_ERROR);
    }

    let mut chunk = [0; 4096];
    let first = size.min(chunk.len());
    body.read_exact(&mut chunk[..first])
        .await
        .map_err(|_| bad)?;
    let project = &chunk[80..112];
    if chunk[0] != 0xe9
        || chunk[12..14] != [0, 0]
        || chunk[23] != 1
        || chunk[32..36] != [0x32, 0x54, 0xcd, 0xab]
        || !project.starts_with(b"wled-solid-native\0")
    {
        return Err(APPLICATION_ERROR);
    }
    let (current, records) = {
        let mut store = store.borrow_mut();
        let current = running_slot(&mut store)
            .map_err(|_| "Could not identify the running firmware slot.")?;
        let records = ota_metadata::read_records(&mut store.flash)
            .map_err(|_| "Could not read firmware slot metadata.")?;
        (current, records)
    };
    let address = SLOT_START[1 - current];
    let active = ota_metadata::selected_record(records, current)
        .filter(|entry| entry.state == VALID)
        .ok_or("The current firmware slot has not been confirmed.")?;
    let mut seq = records
        .into_iter()
        .flatten()
        .map(|entry| entry.seq)
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or("OTA sequence limit reached.")?;
    if (seq - 1) % 2 != (1 - current) as u32 {
        seq = seq.checked_add(1).ok_or("OTA sequence limit reached.")?;
    }
    if seq == u32::MAX {
        return Err("OTA sequence limit reached.");
    }
    let mut hash = Sha256::new();
    let mut written = 0;
    let mut count = first;
    let mut expected = [0; 32];
    while written < size {
        let digest_start = size - 32;
        let hashed = digest_start.saturating_sub(written).min(count);
        hash.update(&chunk[..hashed]);
        if count > hashed {
            let digest_offset = written.saturating_sub(digest_start);
            expected[digest_offset..digest_offset + count - hashed]
                .copy_from_slice(&chunk[hashed..count]);
        }
        let offset = address + written as u32;
        {
            let mut store = store.borrow_mut();
            store
                .flash
                .erase(offset, offset + 4096)
                .map_err(|_| "Could not erase firmware sector.")?;
            store
                .flash
                .write(offset, &chunk[..count])
                .map_err(|_| "Could not write firmware to flash.")?;
        }
        written += count;
        count = (size - written).min(chunk.len());
        if count > 0 {
            body.read_exact(&mut chunk[..count])
                .await
                .map_err(|_| bad)?;
        }
    }
    if hash.finalize()[..] != expected {
        return Err("Firmware checksum mismatch.");
    }
    if let Some(footer) = footer {
        body.read_exact(&mut chunk[..footer.len()])
            .await
            .map_err(|_| bad)?;
        if chunk[..footer.len()] != *footer.as_bytes() {
            return Err(bad);
        }
    }
    ota_metadata::write_record(
        &mut store.borrow_mut().flash,
        Record {
            seq,
            state: NEW,
            index: 1 - active.index,
        },
    )
    .map_err(|_| "Could not activate the firmware.")?;
    Ok(())
}

async fn part(body: &mut Body<'_, '_>) -> Result<alloc::string::String, &'static str> {
    let mut disposition = None;
    for _ in 0..5 {
        let line = body.line().await.map_err(|_| "Invalid multipart upload.")?;
        if line.is_empty() {
            return disposition.ok_or("Missing firmware upload field.");
        }
        if line
            .to_ascii_lowercase()
            .starts_with("content-disposition:")
        {
            disposition = Some(line);
        }
    }
    Err("Invalid multipart upload.")
}
