//! File locks between running launchers.
use std::fs::{File, TryLockError};

/// Holds a file lock until it is dropped.
///
/// Closing the file alone can release the lock late: a process that another
/// thread is starting keeps a copy of the open file until it runs its program.
#[derive(Debug)]
#[must_use = "dropping it releases the lock"]
pub struct Lock(File);

impl Lock {
    pub fn exclusive(file: File) -> Result<Self, TryLockError> {
        file.try_lock()?;
        Ok(Self(file))
    }

    pub fn shared(file: File) -> Result<Self, TryLockError> {
        file.try_lock_shared()?;
        Ok(Self(file))
    }

    /// Waits while another holder has the file to itself.
    pub fn shared_waiting(file: File) -> std::io::Result<Self> {
        file.lock_shared()?;
        Ok(Self(file))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[cfg(test)]
#[test]
fn a_copy_of_the_file_does_not_hold_the_lock() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let open = || File::create(dir.path().join("test.lock"));
    let file = open()?;
    let _copy = file.try_clone()?;
    let lock = Lock::exclusive(file)?;
    assert!(Lock::shared(open()?).is_err());
    drop(lock);
    drop(Lock::exclusive(open()?)?);
    Ok(())
}
