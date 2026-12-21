//! The settings in flash: two slots, the first two sectors of the `nvs` data partition (at
//! 0x9000 in espflash's default table and in the two-slot OTA table to come). The record format
//! and the choice of slot are `wcan_core::settings`; this only moves bytes.

use esp_bootloader_esp_idf::partitions::{
    self, DataPartitionSubType, FlashStorage, PARTITION_TABLE_MAX_LEN, PartitionEntry,
    PartitionType,
};
use wcan_core::settings::{self, Loaded, RECORD_LEN, Settings};

const SECTOR: u32 = 4096;
const NVS_OFFSET: u32 = 0x9000;

#[allow(dead_code)] // Read through `Debug`, in log messages.
#[derive(Debug)]
pub enum Error {
    Partition(partitions::Error),
    /// No `nvs` data partition at 0x9000 with room for two sectors.
    NoPartition,
}

impl From<partitions::Error> for Error {
    fn from(e: partitions::Error) -> Self {
        Error::Partition(e)
    }
}

pub struct Storage {
    flash: FlashStorage<'static>,
    partition: PartitionEntry,
    next_slot: usize,
    next_seq: u32,
}

impl Storage {
    pub fn new(mut flash: FlashStorage<'static>) -> Result<Self, Error> {
        let mut table = [0u8; PARTITION_TABLE_MAX_LEN];
        let partition = partitions::read_partition_table(&mut flash, &mut table)?
            .find_partition(PartitionType::Data(DataPartitionSubType::Nvs))?
            .filter(|p| p.offset() == NVS_OFFSET && p.len() >= 2 * SECTOR)
            .ok_or(Error::NoPartition)?;
        Ok(Self {
            flash,
            partition,
            next_slot: 0,
            next_seq: 0,
        })
    }

    /// The newest stored settings, or the defaults.
    pub fn load(&mut self) -> Result<Loaded, Error> {
        let mut a = [0u8; RECORD_LEN];
        let mut b = [0u8; RECORD_LEN];
        let mut region = self.partition.as_flash_region(&mut self.flash)?;
        region.read(0, &mut a)?;
        region.read(SECTOR, &mut b)?;
        let loaded = settings::load([&a, &b]);
        self.next_slot = loaded.next_slot;
        self.next_seq = loaded.next_seq;
        Ok(loaded)
    }

    pub fn save(&mut self, s: &Settings) -> Result<(), Error> {
        let record = settings::encode(s, self.next_seq);
        let at = self.next_slot as u32 * SECTOR;
        let mut region = self.partition.as_flash_region(&mut self.flash)?;
        region.erase(at, at + SECTOR)?;
        region.write(at, &record)?;
        self.next_slot = 1 - self.next_slot;
        self.next_seq = self.next_seq.wrapping_add(1);
        Ok(())
    }
}
