//! The flash: the settings record, and for firmware updates the OTA slots, the OTA state and the
//! update marker.
//!
//! The settings have two slots, the first two sectors of the `nvs` data partition at 0x9000. The
//! record format and the choice of slot are `wcan_core::settings`; the update rules are
//! `wcan_core::update`. This only moves bytes.
//!
//! Erasing or writing flash suspends the cache, so code in flash waits until it finishes (a
//! sector erase takes tens of milliseconds); the TWAI's receive FIFO may overflow meanwhile on a
//! busy bus.

use esp_bootloader_esp_idf::ota::OtaImageState;
use esp_bootloader_esp_idf::ota_updater::OtaUpdater;
use esp_bootloader_esp_idf::partitions::{
    self, DataPartitionSubType, FlashStorage, PARTITION_TABLE_MAX_LEN, PartitionEntry,
    PartitionType,
};
use pundercan::update::confirm::BootFacts;
use pundercan::update::marker::{self, Marker};
use pundercan::update::transfer::Slot;
use wcan_core::settings::{self, Loaded, RECORD_LEN, Settings};
use wcan_core::update::{self, CHUNK, MARKER_ADDRESS, SECTOR_SIZE};

const SECTOR: u32 = SECTOR_SIZE;
/// Where `nvs` must start for the marker's sector (0xB000) to be its third.
const NVS_OFFSET: u32 = 0x9000;
/// The marker's sector, within `nvs`.
const MARKER_OFFSET: u32 = MARKER_ADDRESS - NVS_OFFSET;
const _: () = assert!(MARKER_OFFSET == 2 * SECTOR);

#[allow(dead_code)] // Read through `Debug`, in log messages.
#[derive(Debug)]
pub enum Error {
    Partition(partitions::Error),
    /// No `nvs` data partition at 0x9000 with room for two sectors, or no OTA slot.
    NoPartition,
    /// An address outside the update slot, or data longer than a read.
    Address,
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
    /// The OTA slot an update writes, once looked up.
    update_slot: Option<PartitionEntry>,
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
            update_slot: None,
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

// --- Firmware updates ----------------------------------------------------------------------------
//
// The OTA slot an update writes, the update marker (its own sector in `nvs`, after the settings'
// two), and the OTA state. Without the two-slot table (a board still on espflash's default table)
// there is no slot and no marker sector, and updates are refused.

impl Storage {
    /// The slot an update writes: the OTA slot not running.
    pub fn next_slot(&mut self) -> Result<Slot, Error> {
        let entry = self.next_slot_entry()?;
        Ok(update::slot(entry.offset(), entry.len()))
    }

    /// The next slot's partition entry, looked up once: the running slot doesn't change until
    /// the restart.
    fn next_slot_entry(&mut self) -> Result<PartitionEntry, Error> {
        if let Some(entry) = self.update_slot {
            return Ok(entry);
        }
        if self.partition.len() < MARKER_OFFSET + SECTOR {
            return Err(Error::NoPartition);
        }
        let mut table = [0u8; PARTITION_TABLE_MAX_LEN];
        let subtype = OtaUpdater::new(&mut self.flash, &mut table)?
            .next_partition()?
            .1;
        let entry = partitions::read_partition_table(&mut self.flash, &mut table)?
            .find_partition(PartitionType::App(subtype))?
            .ok_or(Error::NoPartition)?;
        self.update_slot = Some(entry);
        Ok(entry)
    }

    /// Erases the sector at `address` in the next slot.
    pub fn erase_slot(&mut self, address: u32) -> Result<(), Error> {
        let entry = self.next_slot_entry()?;
        let at = address.checked_sub(entry.offset()).ok_or(Error::Address)?;
        entry
            .as_flash_region(&mut self.flash)?
            .erase(at, at + SECTOR)?;
        Ok(())
    }

    /// Writes `data` (up to one read) at `address` in the next slot, padded with 0xFF to the
    /// 4-byte write granularity.
    pub fn write_slot(&mut self, address: u32, data: &[u8]) -> Result<(), Error> {
        let entry = self.next_slot_entry()?;
        let at = address.checked_sub(entry.offset()).ok_or(Error::Address)?;
        let mut buf = [0xFFu8; CHUNK];
        let buf = buf
            .get_mut(..data.len().next_multiple_of(4))
            .ok_or(Error::Address)?;
        buf[..data.len()].copy_from_slice(data);
        entry.as_flash_region(&mut self.flash)?.write(at, buf)?;
        Ok(())
    }

    /// Writes the marker, then selects the next slot with OTA state New. The marker goes first:
    /// a power cut between the two leaves the old image with a marker for the other slot, which
    /// it clears at boot.
    pub fn activate(&mut self, marker: &Marker) -> Result<(), Error> {
        self.write_marker(Some(marker))?;
        let mut table = [0u8; PARTITION_TABLE_MAX_LEN];
        let mut ota = OtaUpdater::new(&mut self.flash, &mut table)?;
        ota.activate_next_partition()?;
        ota.set_current_ota_state(OtaImageState::New)?;
        Ok(())
    }

    /// What the bootloader and the marker say about the running image.
    pub fn boot_facts(&mut self) -> Result<BootFacts, Error> {
        if self.partition.len() < MARKER_OFFSET + SECTOR {
            return Err(Error::NoPartition);
        }
        let mut table = [0u8; PARTITION_TABLE_MAX_LEN];
        let running = partitions::read_partition_table(&mut self.flash, &mut table)?
            .booted_partition()?
            .ok_or(Error::NoPartition)?;
        let running_slot = running.offset();
        let mut table = [0u8; PARTITION_TABLE_MAX_LEN];
        let mut ota = OtaUpdater::new(&mut self.flash, &mut table)?;
        // Erased otadata (every USB flash erases it) has no state: not pending. Nor is a selected
        // slot that isn't the one running (the bootloader fell back).
        let selected = ota.selected_partition().ok();
        let pending = ota.current_ota_state().ok() == Some(OtaImageState::PendingVerify)
            && selected.is_some_and(|s| running.partition_type() == PartitionType::App(s));
        let mut bytes = [0u8; marker::SIZE];
        self.partition
            .as_flash_region(&mut self.flash)?
            .read(MARKER_OFFSET, &mut bytes)?;
        Ok(BootFacts {
            pending,
            running_slot,
            marker: Marker::decode(&bytes),
        })
    }

    pub fn clear_marker(&mut self) -> Result<(), Error> {
        self.write_marker(None)
    }

    /// Keeps the running image (Valid) or gives it up (Invalid; restart next).
    pub fn set_running_valid(&mut self, valid: bool) -> Result<(), Error> {
        let mut table = [0u8; PARTITION_TABLE_MAX_LEN];
        let mut ota = OtaUpdater::new(&mut self.flash, &mut table)?;
        ota.set_current_ota_state(if valid {
            OtaImageState::Valid
        } else {
            OtaImageState::Invalid
        })?;
        Ok(())
    }

    fn write_marker(&mut self, marker: Option<&Marker>) -> Result<(), Error> {
        let mut region = self.partition.as_flash_region(&mut self.flash)?;
        region.erase(MARKER_OFFSET, MARKER_OFFSET + SECTOR)?;
        if let Some(m) = marker {
            region.write(MARKER_OFFSET, &m.encode())?;
        }
        Ok(())
    }
}
