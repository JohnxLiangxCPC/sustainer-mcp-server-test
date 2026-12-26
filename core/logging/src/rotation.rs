use crate::{
    Event, Result,
    protection::{Identity, Source},
};
use std::{fs::File, io::Write};
use time::Date;

pub struct Sink {
    pub name: &'static str,
    file: File,
    id: Identity,
    day: Date,
    pending: bool,
}
fn due(opened: Date, now: Date, size: u64, limit: u64) -> bool {
    opened != now || size >= limit
}
impl Sink {
    pub fn open(tree: &dyn Source, name: &'static str, day: Date) -> Result<Self> {
        let (file, id) = tree.file(name)?;
        Ok(Self {
            name,
            file,
            id,
            day,
            pending: false,
        })
    }
    pub fn refresh(&mut self, tree: &dyn Source, day: Date, max: u64) -> Result<Option<Event>> {
        let (replacement, id) = tree.file(self.name)?;
        if id != self.id {
            self.sync()?;
            *self = Self {
                name: self.name,
                file: replacement,
                id,
                day,
                pending: false,
            };
            return Ok(Some(Event::RotationComplete));
        }
        if !self.pending && due(self.day, day, self.file.metadata()?.len(), max) {
            self.pending = true;
            return Ok(Some(Event::RotationDue));
        }
        Ok(None)
    }
    pub fn append(&mut self, bytes: &[u8]) -> Result<()> {
        self.file.write_all(bytes)?;
        self.sync()
    }
    pub fn sync(&self) -> Result<()> {
        // Windows handles use FILE_FLAG_WRITE_THROUGH. FlushFileBuffers would
        // require broader write privileges than append-only access.
        #[cfg(target_os = "linux")]
        self.file.sync_all()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn midnight_and_threshold_signal_handover() {
        let day = time::OffsetDateTime::now_utc().date();
        assert!(!due(day, day, 99, 100));
        assert!(due(day, day, 100, 100));
        assert!(due(day, day.next_day().unwrap(), 1, 100));
    }
}
