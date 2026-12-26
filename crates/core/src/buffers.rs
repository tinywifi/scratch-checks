use crate::Format;
use crate::store::{Error, Store, count_replaced, delete_content, format_from, total_size};
use rusqlite::params;

pub(crate) const SLOTS: std::ops::RangeInclusive<u8> = 1..=3;

impl Store {
    /// Copy buffers are numbered 1 to 3. No formats at all empties one.
    pub fn set_buffer(&mut self, slot: u8, formats: &[Format]) -> Result<(), Error> {
        need_slot(slot)?;
        if total_size(formats) > self.max_clip_bytes {
            return Err(Error::TooLarge);
        }
        let tx = self.begin()?;
        let replaced = delete_content(&tx, "buffers WHERE slot", slot.into())?;
        {
            let mut insert = tx.prepare_cached(
                "INSERT OR IGNORE INTO buffers (slot, name, data) VALUES (?1, ?2, ?3)",
            )?;
            for f in formats {
                insert.execute(params![slot, f.name, f.data])?;
            }
        }
        if replaced > 0 {
            count_replaced(&tx)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn buffer(&self, slot: u8) -> Result<Vec<Format>, Error> {
        need_slot(slot)?;
        let mut stmt = self
            .conn
            .prepare_cached("SELECT name, data FROM buffers WHERE slot = ?1 ORDER BY id")?;
        let formats = stmt.query_map([slot], format_from)?;
        Ok(formats.collect::<Result<_, _>>()?)
    }
}

fn need_slot(slot: u8) -> Result<(), Error> {
    if SLOTS.contains(&slot) {
        Ok(())
    } else {
        Err(Error::NoSuchBuffer(slot))
    }
}
