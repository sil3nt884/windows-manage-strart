//! Duplicate files in stages: equal size (from the index), then a hash of samples from the
//! start, middle and end, then a hash of the whole content, and finally a byte-for-byte
//! comparison so a hash collision can never report different files as duplicates. Hard links
//! (one file with several names) are not duplicates and are skipped.

use std::collections::HashMap;
use std::fs::File;
use std::hash::Hasher;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::Tree;

const SAMPLE: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub size: u64,
    pub files: Vec<PathBuf>,
}

impl Group {
    /// Bytes that removing all but one copy would free.
    pub fn reclaimable(&self) -> u64 {
        self.size * (self.files.len() as u64 - 1)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    pub candidates: u64,
    pub bytes_read: u64,
    pub unreadable: Vec<PathBuf>,
    pub cancelled: bool,
}

fn hasher() -> std::hash::DefaultHasher {
    // Same keys within one process run, which is all the comparison needs.
    std::hash::DefaultHasher::new()
}

fn sampled(path: &Path, size: u64, progress: &mut Progress) -> std::io::Result<u64> {
    let mut f = File::open(path)?;
    let mut h = hasher();
    let mut buf = vec![0u8; SAMPLE];
    let offsets = if size as usize <= SAMPLE * 3 { vec![0] } else { vec![0, size / 2 - SAMPLE as u64 / 2, size - SAMPLE as u64] };
    for off in offsets {
        f.seek(SeekFrom::Start(off))?;
        let n = read_full(&mut f, &mut buf)?;
        h.write(&buf[..n]);
        progress.bytes_read += n as u64;
    }
    Ok(h.finish())
}

fn read_full(f: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        let r = f.read(&mut buf[n..])?;
        if r == 0 {
            break;
        }
        n += r;
    }
    Ok(n)
}

fn full(path: &Path, progress: &mut Progress, cancel: &AtomicBool) -> std::io::Result<Option<u64>> {
    let mut f = File::open(path)?;
    let mut h = hasher();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok(Some(h.finish()));
        }
        h.write(&buf[..n]);
        progress.bytes_read += n as u64;
    }
}

fn identical(a: &Path, b: &Path, cancel: &AtomicBool) -> std::io::Result<bool> {
    let (mut fa, mut fb) = (File::open(a)?, File::open(b)?);
    let (mut ba, mut bb) = (vec![0u8; 256 * 1024], vec![0u8; 256 * 1024]);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let na = read_full(&mut fa, &mut ba)?;
        let nb = read_full(&mut fb, &mut bb)?;
        if na != nb || ba[..na] != bb[..nb] {
            return Ok(false);
        }
        if na == 0 {
            return Ok(true);
        }
    }
}

/// Finds duplicate files of at least `min_size` bytes in the tree. Reads file content, so it
/// can take a while; `cancel` stops it between files.
pub fn find(tree: &Tree, min_size: u64, cancel: &AtomicBool) -> (Vec<Group>, Progress) {
    let mut progress = Progress::default();
    let mut by_size: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, n) in tree.nodes.iter().enumerate() {
        // `files == 1` excludes extra names of hard-linked files; reparse points are skipped.
        if !n.is_directory && n.files == 1 && n.size >= min_size.max(1) && !n.is_reparse_point() {
            by_size.entry(n.size).or_default().push(i);
        }
    }
    let mut groups = Vec::new();
    let mut sizes: Vec<u64> = by_size.iter().filter(|(_, v)| v.len() > 1).map(|(s, _)| *s).collect();
    sizes.sort_unstable_by(|a, b| b.cmp(a));
    for size in sizes {
        let nodes = &by_size[&size];
        progress.candidates += nodes.len() as u64;
        let mut stage: HashMap<u64, Vec<PathBuf>> = HashMap::new();
        for &i in nodes {
            if cancel.load(Ordering::Relaxed) {
                progress.cancelled = true;
                return (groups, progress);
            }
            let p = tree.path_of(i);
            match sampled(&p, size, &mut progress) {
                Ok(h) => stage.entry(h).or_default().push(p),
                Err(_) => progress.unreadable.push(p),
            }
        }
        for (_, same_sample) in stage.into_iter().filter(|(_, v)| v.len() > 1) {
            let mut by_full: HashMap<u64, Vec<PathBuf>> = HashMap::new();
            if size as usize <= SAMPLE * 3 {
                // The sample was the whole file.
                by_full.insert(0, same_sample);
            } else {
                for p in same_sample {
                    match full(&p, &mut progress, cancel) {
                        Ok(Some(h)) => by_full.entry(h).or_default().push(p),
                        Ok(None) => {
                            progress.cancelled = true;
                            return (groups, progress);
                        }
                        Err(_) => progress.unreadable.push(p),
                    }
                }
            }
            for (_, mut candidates) in by_full.into_iter().filter(|(_, v)| v.len() > 1) {
                // Confirm byte for byte against each group's first member.
                while candidates.len() > 1 {
                    let first = candidates.remove(0);
                    let mut same = vec![first.clone()];
                    let mut rest = Vec::new();
                    for c in candidates {
                        match identical(&first, &c, cancel) {
                            Ok(true) => same.push(c),
                            Ok(false) => rest.push(c),
                            Err(_) => progress.unreadable.push(c),
                        }
                    }
                    if same.len() > 1 {
                        same.sort();
                        groups.push(Group { size, files: same });
                    }
                    candidates = rest;
                }
            }
        }
    }
    groups.sort_by(|a, b| b.reclaimable().cmp(&a.reclaimable()).then(a.files.cmp(&b.files)));
    (groups, progress)
}
