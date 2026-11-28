use alloc::format;

use crc::{CRC_32_ISO_HDLC, Crc};
use embedded_storage::nor_flash::{NorFlash, ReadNorFlash};
use esp_bootloader_esp_idf::partitions::{PARTITION_TABLE_MAX_LEN, read_partition_table};
use sha2::{Digest, Sha256};

use crate::{
    settings::{Settings, Store},
    web::Body,
};

const HEADER: usize = 288;
const SLOT_SIZE: usize = 0x1c0000;
const SLOT_START: [u32; 2] = [0x10000, 0x1d0000];
const META: [u32; 2] = [0x390000, 0x391000];
const NEW: u32 = 0;
const PENDING: u32 = 1;
const VALID: u32 = 2;
const CRC: Crc<u32> = Crc::<u32>::new(&crc::Algorithm {
    init: 0,
    ..CRC_32_ISO_HDLC
});
const APPLICATION_ERROR: &str = "Select a WLED Solid Rust OTA image.";

#[derive(Clone, Copy)]
struct Record {
    seq: u32,
    state: u32,
    index: usize,
}

impl Record {
    fn slot(self) -> usize {
        ((self.seq - 1) % 2) as usize
    }
}

fn read_record(store: &mut Store, index: usize) -> Option<Record> {
    let mut data = [0; 32];
    store.flash.read(META[index], &mut data).ok()?;
    let seq = u32::from_le_bytes(data[..4].try_into().ok()?);
    let state = u32::from_le_bytes(data[24..28].try_into().ok()?);
    let checksum = u32::from_le_bytes(data[28..].try_into().ok()?);
    (seq != 0 && seq != u32::MAX && checksum == CRC.checksum(&data[..4])).then_some(Record {
        seq,
        state,
        index,
    })
}

fn write_record(store: &mut Store, record: Record) -> Result<(), ()> {
    let address = META[record.index];
    let mut bytes = [0xff; 32];
    let seq = record.seq.to_le_bytes();
    bytes[..4].copy_from_slice(&seq);
    bytes[24..28].copy_from_slice(&record.state.to_le_bytes());
    bytes[28..].copy_from_slice(&CRC.checksum(&seq).to_le_bytes());
    store.flash.erase(address, address + 4096).map_err(|_| ())?;
    store.flash.write(address, &bytes).map_err(|_| ())
}

fn running_slot(store: &mut Store) -> Option<usize> {
    let mut buffer = [0; PARTITION_TABLE_MAX_LEN];
    let table = read_partition_table(&mut store.flash, &mut buffer).ok()?;
    let offset = table.booted_partition().ok()??.offset();
    SLOT_START.iter().position(|address| *address == offset)
}

fn selected_record(records: [Option<Record>; 2], slot: usize) -> Option<Record> {
    records
        .into_iter()
        .flatten()
        .filter(|record| record.slot() == slot && record.state != 3 && record.state != 4)
        .max_by_key(|record| record.seq)
}

pub fn awaiting_confirmation(store: &mut Store) -> bool {
    let Some(slot) = running_slot(store) else {
        return false;
    };
    let records = [read_record(store, 0), read_record(store, 1)];
    selected_record(records, slot)
        .is_some_and(|record| record.state == NEW || record.state == PENDING)
}

pub fn confirm(store: &mut Store) {
    let Some(slot) = running_slot(store) else {
        return;
    };
    let records = [read_record(store, 0), read_record(store, 1)];
    let record = selected_record(records, slot).unwrap_or(Record {
        seq: slot as u32 + 1,
        state: NEW,
        index: 0,
    });
    if record.state != VALID {
        let _ = write_record(
            store,
            Record {
                state: VALID,
                ..record
            },
        );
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
    store: &mut Store,
    settings: &Settings,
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
        if !key_matches(&key, &settings.update_key) {
            return Err("Incorrect firmware update key.");
        }
        if body.line().await.map_err(|_| bad)? != delimiter
            || !part(body).await?.contains("name=\"file\"")
        {
            return Err(bad);
        }
        footer = Some(format!("\r\n{delimiter}--\r\n"));
    } else if content_type != Some("application/octet-stream")
        || !key.is_some_and(|key| key_matches(key, &settings.update_key))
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
    let current = running_slot(store).ok_or("Could not identify the running firmware slot.")?;
    let address = SLOT_START[1 - current];
    let records = [read_record(store, 0), read_record(store, 1)];
    let active = selected_record(records, current)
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
        store
            .flash
            .erase(offset, offset + 4096)
            .map_err(|_| "Could not erase firmware sector.")?;
        store
            .flash
            .write(offset, &chunk[..count])
            .map_err(|_| "Could not write firmware to flash.")?;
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
    write_record(
        store,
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
