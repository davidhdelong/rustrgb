use crc::{CRC_32_ISO_HDLC, Crc};
use embedded_storage::nor_flash::{NorFlash, ReadNorFlash};

const META: [u32; 2] = [0x390000, 0x391000];
const SECTOR_SIZE: u32 = 4096;
pub const NEW: u32 = 0;
const PENDING: u32 = 1;
pub const VALID: u32 = 2;
const INVALID: u32 = 3;
const ABORTED: u32 = 4;
const CRC: Crc<u32> = Crc::<u32>::new(&crc::Algorithm {
    init: 0,
    ..CRC_32_ISO_HDLC
});

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    pub seq: u32,
    pub state: u32,
    pub index: usize,
}

impl Record {
    fn slot(self) -> usize {
        ((self.seq - 1) % 2) as usize
    }
}

pub fn read_records(flash: &mut impl ReadNorFlash) -> Result<[Option<Record>; 2], ()> {
    Ok([read_record(flash, 0)?, read_record(flash, 1)?])
}

fn read_record(flash: &mut impl ReadNorFlash, index: usize) -> Result<Option<Record>, ()> {
    let mut data = [0; 32];
    flash.read(META[index], &mut data).map_err(|_| ())?;
    let seq = u32::from_le_bytes(data[..4].try_into().unwrap());
    let state = u32::from_le_bytes(data[24..28].try_into().unwrap());
    let checksum = u32::from_le_bytes(data[28..].try_into().unwrap());
    Ok(
        (seq != 0 && seq != u32::MAX && checksum == CRC.checksum(&data[..4])).then_some(Record {
            seq,
            state,
            index,
        }),
    )
}

pub fn write_record(flash: &mut impl NorFlash, record: Record) -> Result<(), ()> {
    let address = META[record.index];
    let mut bytes = [0xff; 32];
    let seq = record.seq.to_le_bytes();
    bytes[..4].copy_from_slice(&seq);
    bytes[24..28].copy_from_slice(&record.state.to_le_bytes());
    bytes[28..].copy_from_slice(&CRC.checksum(&seq).to_le_bytes());
    flash
        .erase(address, address + SECTOR_SIZE)
        .map_err(|_| ())?;
    flash.write(address, &bytes).map_err(|_| ())
}

pub fn selected_record(records: [Option<Record>; 2], slot: usize) -> Option<Record> {
    records
        .into_iter()
        .flatten()
        .filter(|record| record.slot() == slot && !matches!(record.state, INVALID | ABORTED))
        .max_by_key(|record| record.seq)
}

#[derive(Clone, Copy)]
pub enum Confirmation {
    Confirmed,
    Write { record: Record, trial: bool },
}

impl Confirmation {
    pub fn for_slot(records: [Option<Record>; 2], slot: usize) -> Self {
        match selected_record(records, slot) {
            Some(Record { state: VALID, .. }) => Self::Confirmed,
            Some(record) => Self::Write {
                record: Record {
                    state: VALID,
                    ..record
                },
                trial: matches!(record.state, NEW | PENDING),
            },
            None => Self::Write {
                record: Record {
                    seq: slot as u32 + 1,
                    state: VALID,
                    index: selected_record(records, 1 - slot).map_or(0, |other| 1 - other.index),
                },
                trial: false,
            },
        }
    }

    pub fn rollback_due(confirmation: Option<Self>, uptime_secs: u64) -> bool {
        uptime_secs >= 75 && matches!(confirmation, Some(Self::Write { trial: true, .. }))
    }

    pub fn commit(self, flash: &mut impl NorFlash) -> Result<(), ()> {
        if let Self::Write { record, .. } = self {
            // A retry must use the same sector even if the failed write erased the trial record.
            if read_record(flash, record.index)? != Some(record) {
                write_record(flash, record)?;
                if read_record(flash, record.index)? != Some(record) {
                    return Err(());
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use embedded_storage::nor_flash::{ErrorType, NorFlashErrorKind};

    struct Flash {
        data: [[u8; 32]; 2],
        fail_write: bool,
        skip_write: bool,
        unreadable_sector: Option<u32>,
    }

    impl Flash {
        fn new() -> Self {
            Self {
                data: [[0xff; 32]; 2],
                fail_write: false,
                skip_write: false,
                unreadable_sector: None,
            }
        }
    }

    impl ErrorType for Flash {
        type Error = NorFlashErrorKind;
    }

    impl ReadNorFlash for Flash {
        const READ_SIZE: usize = 1;

        fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Self::Error> {
            if self.unreadable_sector == Some(offset) {
                return Err(NorFlashErrorKind::Other);
            }
            bytes
                .copy_from_slice(&self.data[META.iter().position(|&addr| addr == offset).unwrap()]);
            Ok(())
        }

        fn capacity(&self) -> usize {
            (META[1] + SECTOR_SIZE) as usize
        }
    }

    impl NorFlash for Flash {
        const WRITE_SIZE: usize = 1;
        const ERASE_SIZE: usize = SECTOR_SIZE as usize;

        fn erase(&mut self, from: u32, to: u32) -> Result<(), Self::Error> {
            assert_eq!(to - from, SECTOR_SIZE);
            self.data[META.iter().position(|&addr| addr == from).unwrap()].fill(0xff);
            Ok(())
        }

        fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Self::Error> {
            if core::mem::take(&mut self.fail_write) {
                return Err(NorFlashErrorKind::Other);
            }
            if !core::mem::take(&mut self.skip_write) {
                self.data[META.iter().position(|&addr| addr == offset).unwrap()]
                    .copy_from_slice(bytes);
            }
            Ok(())
        }
    }

    const PREVIOUS: Record = Record {
        seq: 3,
        state: VALID,
        index: 0,
    };
    const TRIAL: Record = Record {
        seq: 4,
        state: PENDING,
        index: 1,
    };
    const CONFIRMED: Record = Record {
        state: VALID,
        ..TRIAL
    };

    #[test]
    fn confirmation_retries_in_the_same_sector_after_a_failed_write() {
        let mut flash = Flash::new();
        write_record(&mut flash, PREVIOUS).unwrap();
        write_record(&mut flash, TRIAL).unwrap();
        let confirm = Confirmation::for_slot(read_records(&mut flash).unwrap(), 1);
        assert!(Confirmation::rollback_due(Some(confirm), 75));
        flash.fail_write = true;
        assert!(confirm.commit(&mut flash).is_err());
        assert_eq!(read_records(&mut flash).unwrap(), [Some(PREVIOUS), None]);
        confirm.commit(&mut flash).unwrap();
        assert_eq!(
            read_records(&mut flash).unwrap(),
            [Some(PREVIOUS), Some(CONFIRMED)]
        );
    }

    #[test]
    fn confirmation_requires_flash_readback_even_when_the_write_reports_success() {
        let mut flash = Flash::new();
        write_record(&mut flash, TRIAL).unwrap();
        let confirm = Confirmation::for_slot(read_records(&mut flash).unwrap(), 1);
        flash.skip_write = true;
        assert!(confirm.commit(&mut flash).is_err());
        confirm.commit(&mut flash).unwrap();
        assert_eq!(read_record(&mut flash, 1).unwrap(), Some(CONFIRMED));
    }

    #[test]
    fn record_read_errors_stay_distinct_from_blank_flash() {
        let mut flash = Flash::new();
        assert_eq!(read_records(&mut flash).unwrap(), [None, None]);
        flash.unreadable_sector = Some(META[0]);
        assert!(read_records(&mut flash).is_err());
    }

    #[test]
    fn rollback_deadline_applies_only_to_a_known_trial() {
        let mut flash = Flash::new();
        write_record(&mut flash, PREVIOUS).unwrap();
        write_record(&mut flash, TRIAL).unwrap();
        let confirmed = Confirmation::for_slot(read_records(&mut flash).unwrap(), 0);
        let trial = Confirmation::for_slot(read_records(&mut flash).unwrap(), 1);
        assert!(!Confirmation::rollback_due(Some(trial), 74));
        assert!(Confirmation::rollback_due(Some(trial), 75));
        assert!(!Confirmation::rollback_due(Some(confirmed), 75));

        flash.unreadable_sector = Some(META[1]);
        assert_eq!(read_record(&mut flash, 0), Ok(Some(PREVIOUS)));
        for elapsed in [75, 150] {
            let unknown = read_records(&mut flash)
                .ok()
                .map(|records| Confirmation::for_slot(records, 0));
            assert!(unknown.is_none());
            assert!(!Confirmation::rollback_due(unknown, elapsed));
        }

        flash.unreadable_sector = None;
        let recovered = Confirmation::for_slot(read_records(&mut flash).unwrap(), 0);
        assert!(!Confirmation::rollback_due(Some(recovered), 150));
    }
}
