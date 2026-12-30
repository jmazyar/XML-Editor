//! Reads a file on a thread of its own, a little ahead of the work on it. So
//! the disk and the processor are busy at the same time.

use std::fs::File;
use std::io::{self, Read};
use std::sync::mpsc::{Receiver, Sender, channel, sync_channel};

/// How much is read at once. No more than four such blocks are in memory.
const BLOCK: usize = 1024 * 1024;

pub(crate) struct Ahead {
    blocks: Receiver<io::Result<Vec<u8>>>,
    /// Gives blocks back, to be filled again.
    used: Sender<Vec<u8>>,
    block: Vec<u8>,
    at: usize,
}

impl Ahead {
    /// Reads up to `len` bytes from where `file` is. Dropping it stops the
    /// thread.
    pub fn new(mut file: File, len: u64) -> io::Result<Self> {
        let (send, blocks) = sync_channel(2);
        let (used, spare) = channel::<Vec<u8>>();
        std::thread::Builder::new()
            .name("read".into())
            .spawn(move || {
                let mut left = len;
                while left > 0 {
                    let spare = spare.try_recv();
                    let mut block = spare.unwrap_or_else(|_| Vec::with_capacity(BLOCK));
                    block.clear();
                    let wanted = left.min(BLOCK as u64);
                    let message = match (&mut file).take(wanted).read_to_end(&mut block) {
                        Ok(0) => return,
                        Ok(read) => {
                            left -= read as u64;
                            Ok(block)
                        }
                        Err(error) => Err(error),
                    };
                    let failed = message.is_err();
                    if send.send(message).is_err() || failed {
                        return;
                    }
                }
            })?;
        Ok(Self {
            blocks,
            used,
            block: Vec::new(),
            at: 0,
        })
    }

    /// What comes next, or nothing at the end.
    pub fn block(&mut self) -> io::Result<&[u8]> {
        if self.at == self.block.len() {
            let new = match self.blocks.recv() {
                Ok(block) => block?,
                // The thread has ended.
                Err(_) => Vec::new(),
            };
            let old = std::mem::replace(&mut self.block, new);
            if old.capacity() > 0 {
                // Nobody needs it at the end.
                let _ = self.used.send(old);
            }
            self.at = 0;
        }
        let from = std::mem::replace(&mut self.at, self.block.len());
        Ok(&self.block[from..])
    }
}

impl Read for Ahead {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let block = self.block()?;
        let (all, len) = (block.len(), block.len().min(out.len()));
        out[..len].copy_from_slice(&block[..len]);
        // The rest is for the next time.
        self.at -= all - len;
        Ok(len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_everything_once() {
        let content: Vec<u8> = (0..3 * BLOCK + 77).map(|n| (n % 251) as u8).collect();
        let name = format!("xml-editor-ahead-{}", std::process::id());
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, &content).unwrap();
        let mut out = Vec::new();
        let mut ahead = Ahead::new(File::open(&path).unwrap(), u64::MAX).unwrap();
        let mut few = [0; 10];
        ahead.read_exact(&mut few).unwrap();
        ahead.read_to_end(&mut out).unwrap();
        assert!(few == content[..10] && out == content[10..]);
        // Only a part, and stopping early.
        let mut part = Vec::new();
        let some = BLOCK as u64 + 5;
        let mut ahead = Ahead::new(File::open(&path).unwrap(), some).unwrap();
        ahead.read_to_end(&mut part).unwrap();
        assert!(part == content[..BLOCK + 5]);
        drop(Ahead::new(File::open(&path).unwrap(), u64::MAX).unwrap());
        std::fs::remove_file(&path).unwrap();
    }
}
