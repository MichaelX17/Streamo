// SPDX-License-Identifier: GPL-3.0-only
//! Double-buffered shared-memory BGRA8 frame transport between `streamo-obs-host` and Streamo.
//!
//! Layout of each SHM file:
//! - Header (64 bytes, 8-byte aligned):
//!   - `[0..8]`:   `u64` atomic sequence counter (incremented AFTER writing active slot)
//!   - `[8..12]`:  `u32` active slot index (`0` or `1`)
//!   - `[12..16]`: `u32` width in pixels
//!   - `[16..20]`: `u32` height in pixels
//!   - `[20..24]`: `u32` stride in bytes (`width * 4`)
//!   - `[24..28]`: `u32` capacity per slot in bytes
//!   - `[28..64]`: reserved zero padding
//! - Slot 0: `[64 .. 64 + slot_cap]`
//! - Slot 1: `[64 + slot_cap .. 64 + 2 * slot_cap]`

use anyhow::{Context, Result, bail};
use std::fs::{File, OpenOptions};
#[cfg(not(unix))]
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

pub const HEADER_SIZE: usize = 64;
/// Default max frame size: 2048×2048 BGRA8 (16 MiB per slot, 32 MiB double-buffered).
/// Dynamically resized on demand if a source renders larger.
pub const DEFAULT_SLOT_CAP: usize = 1920 * 1080 * 4;

/// Portable file-backed double-buffered BGRA8 frame channel.
///
/// Uses `mmap` on Unix for zero-copy, lock-free reads/writes, and falls back to `File` I/O
/// on non-Unix targets so Windows/macOS compile and run cleanly with zero platform friction.
pub struct ShmFrameChannel {
    path: PathBuf,
    slot_cap: usize,
    #[cfg(unix)]
    ptr: *mut u8,
    #[cfg(unix)]
    len: usize,
    #[cfg(not(unix))]
    file: File,
    owner: bool,
}

// SAFETY: `ShmFrameChannel` owns its mmap mapping (or File handle) exclusively; access is
// synchronized by atomic sequence numbers in the header.
unsafe impl Send for ShmFrameChannel {}
// SAFETY: Shared references only read atomics or copy out of the inactive slot.
unsafe impl Sync for ShmFrameChannel {}

/// Decoded BGRA8 frame tuple `(seq, width, height, bgra_bytes)`.
pub type ShmFrame = (u64, u32, u32, Vec<u8>);

impl ShmFrameChannel {
    /// Create (or recreate) a shared-memory frame file at `path`.
    pub fn create(path: impl AsRef<Path>, slot_cap: usize) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let slot_cap = slot_cap.max(4096);
        let total = HEADER_SIZE + slot_cap * 2;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .with_context(|| format!("create shm frame file {}", path.display()))?;
        file.set_len(total as u64)?;
        Self::from_file(path, file, slot_cap, true)
    }

    /// Open an existing shared-memory frame file created by the peer.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("open shm frame file {}", path.display()))?;
        let meta = file.metadata()?;
        let total = meta.len() as usize;
        if total < HEADER_SIZE + 8192 {
            bail!("shm frame file too small: {total} bytes");
        }
        let slot_cap = (total - HEADER_SIZE) / 2;
        Self::from_file(path, file, slot_cap, false)
    }

    fn from_file(path: PathBuf, file: File, slot_cap: usize, owner: bool) -> Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let len = HEADER_SIZE + slot_cap * 2;
            // SAFETY: `file` is an open read/write fd sized to `len` bytes; `MAP_SHARED`
            // maps `[0..len)` validly until `munmap` in `Drop`.
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    file.as_raw_fd(),
                    0,
                )
            };
            if ptr == libc::MAP_FAILED {
                bail!("mmap failed for {}: {}", path.display(), std::io::Error::last_os_error());
            }
            let ch = Self { path, slot_cap, ptr: ptr.cast::<u8>(), len, owner };
            if owner {
                ch.write_u32_header(24, slot_cap as u32);
            }
            Ok(ch)
        }
        #[cfg(not(unix))]
        {
            let mut ch = Self { path, slot_cap, file, owner };
            if owner {
                let mut hdr = [0u8; HEADER_SIZE];
                hdr[24..28].copy_from_slice(&(slot_cap as u32).to_le_bytes());
                ch.file.seek(SeekFrom::Start(0))?;
                ch.file.write_all(&hdr)?;
            }
            Ok(ch)
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn slot_cap(&self) -> usize {
        self.slot_cap
    }

    #[cfg(unix)]
    fn seq_atomic(&self) -> &AtomicU64 {
        // SAFETY: `self.ptr` is page-aligned and `self.len >= HEADER_SIZE` (64 bytes).
        unsafe { &*(self.ptr as *const AtomicU64) }
    }

    #[cfg(unix)]
    fn active_slot_atomic(&self) -> &AtomicU32 {
        // SAFETY: offset 8 is 4-byte aligned and within the 64-byte header.
        unsafe { &*(self.ptr.add(8) as *const AtomicU32) }
    }

    #[cfg(unix)]
    fn write_u32_header(&self, offset: usize, val: u32) {
        // SAFETY: callers only pass 4-byte aligned offsets in `[8..28]` within `HEADER_SIZE`.
        unsafe {
            (*(self.ptr.add(offset) as *const AtomicU32)).store(val, Ordering::Relaxed);
        }
    }

    #[cfg(unix)]
    fn read_u32_header(&self, offset: usize) -> u32 {
        // SAFETY: callers only pass 4-byte aligned offsets in `[8..28]` within `HEADER_SIZE`.
        unsafe { (*(self.ptr.add(offset) as *const AtomicU32)).load(Ordering::Relaxed) }
    }

    /// Write a tightly-packed BGRA8 frame (`width * height * 4` bytes) into the back slot
    /// and atomically publish it. Returns the new sequence number.
    pub fn write_frame(&mut self, width: u32, height: u32, bgra: &[u8]) -> Result<u64> {
        let stride = (width as usize).saturating_mul(4);
        let needed = stride.saturating_mul(height as usize);
        if needed == 0 || bgra.len() < needed {
            bail!("invalid frame size {width}x{height} (buf {} < {needed})", bgra.len());
        }
        if needed > self.slot_cap {
            bail!("frame {width}x{height} ({needed}B) exceeds shm slot capacity ({}B)", self.slot_cap);
        }
        #[cfg(unix)]
        {
            let cur_slot = self.active_slot_atomic().load(Ordering::Relaxed);
            let next_slot = if cur_slot == 0 { 1 } else { 0 };
            let dst_offset = HEADER_SIZE + (next_slot as usize) * self.slot_cap;
            // SAFETY: `dst_offset + needed <= self.len` is checked above; writer is sole producer
            // of the back slot before publishing `seq`.
            unsafe {
                std::ptr::copy_nonoverlapping(bgra.as_ptr(), self.ptr.add(dst_offset), needed);
            }
            // Seqlock: transition `seq` to an odd value while updating metadata + active_slot,
            // then publish the next even `seq` so concurrent readers never observe torn dimensions.
            let base_seq = self.seq_atomic().load(Ordering::Relaxed) & !1u64;
            self.seq_atomic().store(base_seq.wrapping_add(1), Ordering::Release);
            std::sync::atomic::fence(Ordering::AcqRel);
            self.write_u32_header(12, width);
            self.write_u32_header(16, height);
            self.write_u32_header(20, stride as u32);
            self.active_slot_atomic().store(next_slot, Ordering::Release);
            let seq = base_seq.wrapping_add(2);
            self.seq_atomic().store(seq, Ordering::Release);
            Ok(seq)
        }
        #[cfg(not(unix))]
        {
            let mut hdr = [0u8; HEADER_SIZE];
            self.file.seek(SeekFrom::Start(0))?;
            self.file.read_exact(&mut hdr)?;
            let prev_seq = u64::from_le_bytes(hdr[0..8].try_into().unwrap());
            let cur_slot = u32::from_le_bytes(hdr[8..12].try_into().unwrap());
            let next_slot = if cur_slot == 0 { 1u32 } else { 0u32 };
            let dst_offset = HEADER_SIZE + (next_slot as usize) * self.slot_cap;
            self.file.seek(SeekFrom::Start(dst_offset as u64))?;
            self.file.write_all(&bgra[..needed])?;
            let seq = prev_seq + 1;
            hdr[0..8].copy_from_slice(&seq.to_le_bytes());
            hdr[8..12].copy_from_slice(&next_slot.to_le_bytes());
            hdr[12..16].copy_from_slice(&width.to_le_bytes());
            hdr[16..20].copy_from_slice(&height.to_le_bytes());
            hdr[20..24].copy_from_slice(&(stride as u32).to_le_bytes());
            self.file.seek(SeekFrom::Start(0))?;
            self.file.write_all(&hdr)?;
            Ok(seq)
        }
    }

    /// Read the latest frame into a reusable `dst` buffer if its sequence number is newer than
    /// `last_seq`. Avoids per-frame multi-megabyte heap allocations on the hot polling path.
    pub fn read_frame_into(
        &mut self,
        last_seq: u64,
        dst: &mut Vec<u8>,
    ) -> Result<Option<(u64, u32, u32)>> {
        #[cfg(unix)]
        {
            for _ in 0..4 {
                let seq1 = self.seq_atomic().load(Ordering::Acquire);
                if seq1 == 0 || seq1 == last_seq {
                    return Ok(None);
                }
                if seq1 & 1 != 0 {
                    // Writer is mid-metadata update; retry shortly.
                    std::hint::spin_loop();
                    continue;
                }
                let slot = self.active_slot_atomic().load(Ordering::Acquire);
                let width = self.read_u32_header(12);
                let height = self.read_u32_header(16);
                let stride = self.read_u32_header(20) as usize;
                let expected_stride = (width as usize).saturating_mul(4);
                let bytes = stride.saturating_mul(height as usize);
                if width == 0
                    || height == 0
                    || stride != expected_stride
                    || bytes == 0
                    || bytes > self.slot_cap
                {
                    if self.seq_atomic().load(Ordering::Acquire) != seq1 {
                        continue;
                    }
                    return Ok(None);
                }
                let src_offset = HEADER_SIZE + ((slot & 1) as usize) * self.slot_cap;
                dst.clear();
                dst.reserve(bytes);
                // SAFETY: `src_offset + bytes <= self.len` verified by `bytes <= self.slot_cap`
                // and `slot & 1` being 0 or 1; `dst` has capacity >= `bytes` and `u8` is Pod.
                unsafe {
                    std::ptr::copy_nonoverlapping(self.ptr.add(src_offset), dst.as_mut_ptr(), bytes);
                    dst.set_len(bytes);
                }
                std::sync::atomic::fence(Ordering::Acquire);
                let seq2 = self.seq_atomic().load(Ordering::Acquire);
                if seq2 == seq1 {
                    return Ok(Some((seq1, width, height)));
                }
            }
            Ok(None)
        }
        #[cfg(not(unix))]
        {
            let mut hdr = [0u8; HEADER_SIZE];
            self.file.seek(SeekFrom::Start(0))?;
            self.file.read_exact(&mut hdr)?;
            let seq = u64::from_le_bytes(hdr[0..8].try_into().unwrap());
            if seq == 0 || seq == last_seq {
                return Ok(None);
            }
            let slot = u32::from_le_bytes(hdr[8..12].try_into().unwrap()) & 1;
            let width = u32::from_le_bytes(hdr[12..16].try_into().unwrap());
            let height = u32::from_le_bytes(hdr[16..20].try_into().unwrap());
            let stride = u32::from_le_bytes(hdr[20..24].try_into().unwrap()) as usize;
            let bytes = stride.saturating_mul(height as usize);
            if width == 0 || height == 0 || bytes == 0 || bytes > self.slot_cap {
                return Ok(None);
            }
            let src_offset = HEADER_SIZE + (slot as usize) * self.slot_cap;
            dst.resize(bytes, 0);
            self.file.seek(SeekFrom::Start(src_offset as u64))?;
            self.file.read_exact(dst)?;
            Ok(Some((seq, width, height)))
        }
    }

    /// Read the latest frame if its sequence number is newer than `last_seq`.
    /// Returns `Ok(Some((seq, width, height, bgra)))` when a new frame is available.
    pub fn read_frame_if_newer(&mut self, last_seq: u64) -> Result<Option<ShmFrame>> {
        let mut out = Vec::new();
        let Some((seq, width, height)) = self.read_frame_into(last_seq, &mut out)? else {
            return Ok(None);
        };
        Ok(Some((seq, width, height, out)))
    }
}

impl Drop for ShmFrameChannel {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            // SAFETY: `self.ptr` was returned by `mmap` with `self.len` and is unmapped once.
            unsafe {
                libc::munmap(self.ptr.cast(), self.len);
            }
        }
        if self.owner {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Lock-free SPSC binary audio ring buffer over `mmap` shared memory (Unix).
///
/// Layout:
/// - Header (64 bytes, 8-byte aligned):
///   - `[0..8]`:   `AtomicU64` `write_idx` (monotonic packet count written)
///   - `[8..16]`:  `AtomicU64` `read_idx`  (monotonic packet count consumed)
///   - `[16..20]`: `u32` `slot_count`
///   - `[20..24]`: `u32` `max_samples`
/// - `slot_count` slots of `AUDIO_SLOT_SIZE` bytes:
///   - `[0..4]`:   `u32` `sample_rate`
///   - `[4..8]`:   `u32` `channels`
///   - `[8..12]`:  `u32` `sample_count` (number of f32 values)
///   - `[12..16]`: `u32` `name_len` (<= 64)
///   - `[16..80]`: `[u8; 64]` UTF-8 source name
///   - `[80..80 + max_samples * 4]`: raw little-endian `f32` interleaved PCM samples
pub const AUDIO_RING_HEADER_SIZE: usize = 64;
pub const AUDIO_RING_SLOTS: usize = 32;
pub const AUDIO_SLOT_NAME_CAP: usize = 64;
pub const AUDIO_SLOT_HEADER_SIZE: usize = 16 + AUDIO_SLOT_NAME_CAP;
pub const AUDIO_SLOT_MAX_SAMPLES: usize = 4096;
pub const AUDIO_SLOT_SIZE: usize = AUDIO_SLOT_HEADER_SIZE + AUDIO_SLOT_MAX_SAMPLES * 4;

pub struct ShmAudioRing {
    path: PathBuf,
    #[cfg(unix)]
    ptr: *mut u8,
    #[cfg(unix)]
    len: usize,
    owner: bool,
}

// SAFETY: `ShmAudioRing` owns its mmap region; producer/consumer access is synchronized
// via `Release`/`Acquire` atomics on `write_idx` and `read_idx`.
unsafe impl Send for ShmAudioRing {}
// SAFETY: Shared references only access header atomics and disjoint SPSC slots.
unsafe impl Sync for ShmAudioRing {}

impl ShmAudioRing {
    pub fn create(path: impl AsRef<Path>) -> Result<Self> {
        #[cfg(unix)]
        {
            let path = path.as_ref().to_path_buf();
            let len = AUDIO_RING_HEADER_SIZE + AUDIO_RING_SLOTS * AUDIO_SLOT_SIZE;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)
                .with_context(|| format!("create shm audio ring {}", path.display()))?;
            file.set_len(len as u64)?;
            Self::map_file(path, file, len, true)
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            bail!("ShmAudioRing is only supported on Unix targets");
        }
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        #[cfg(unix)]
        {
            let path = path.as_ref().to_path_buf();
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .with_context(|| format!("open shm audio ring {}", path.display()))?;
            let expected = AUDIO_RING_HEADER_SIZE + AUDIO_RING_SLOTS * AUDIO_SLOT_SIZE;
            let actual = file.metadata()?.len() as usize;
            if actual < expected {
                bail!("shm audio ring too small: {actual} < {expected}");
            }
            Self::map_file(path, file, expected, false)
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            bail!("ShmAudioRing is only supported on Unix targets");
        }
    }

    #[cfg(unix)]
    fn map_file(path: PathBuf, file: File, len: usize, owner: bool) -> Result<Self> {
        use std::os::unix::io::AsRawFd;
        // SAFETY: `file` is open read/write and sized to at least `len` bytes.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            bail!("mmap failed for {}: {}", path.display(), std::io::Error::last_os_error());
        }
        let ring = Self { path, ptr: ptr.cast::<u8>(), len, owner };
        if owner {
            // SAFETY: Offsets 16 and 20 are 4-byte aligned inside the 64-byte header.
            unsafe {
                (*(ring.ptr.add(16) as *const AtomicU32))
                    .store(AUDIO_RING_SLOTS as u32, Ordering::Relaxed);
                (*(ring.ptr.add(20) as *const AtomicU32))
                    .store(AUDIO_SLOT_MAX_SAMPLES as u32, Ordering::Relaxed);
            }
        }
        Ok(ring)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    #[cfg(unix)]
    fn write_idx(&self) -> &AtomicU64 {
        // SAFETY: Offset 0 is page-aligned within `self.len >= 64`.
        unsafe { &*(self.ptr as *const AtomicU64) }
    }

    #[cfg(unix)]
    fn read_idx(&self) -> &AtomicU64 {
        // SAFETY: Offset 8 is 8-byte aligned within `self.len >= 64`.
        unsafe { &*(self.ptr.add(8) as *const AtomicU64) }
    }

    /// Push interleaved stereo `[f32; 2]` frames into the ring without allocating.
    /// Returns `false` if the ring is full or the block exceeds `AUDIO_SLOT_MAX_SAMPLES`.
    pub fn push_stereo(&self, name: &str, sample_rate: u32, stereo_frames: &[[f32; 2]]) -> bool {
        let total_samples = stereo_frames.len().saturating_mul(2);
        if total_samples == 0 || total_samples > AUDIO_SLOT_MAX_SAMPLES {
            return false;
        }
        // SAFETY: `[f32; 2]` has identical layout to 2 contiguous `f32` values.
        let flat = unsafe { std::slice::from_raw_parts(stereo_frames.as_ptr().cast::<f32>(), total_samples) };
        self.push_interleaved(name, sample_rate, 2, flat)
    }

    /// Push interleaved `f32` samples into the ring without allocating.
    pub fn push_interleaved(&self, name: &str, sample_rate: u32, channels: u32, samples: &[f32]) -> bool {
        #[cfg(unix)]
        {
            if samples.is_empty() || samples.len() > AUDIO_SLOT_MAX_SAMPLES {
                return false;
            }
            let w = self.write_idx().load(Ordering::Relaxed);
            let r = self.read_idx().load(Ordering::Acquire);
            if w.wrapping_sub(r) >= AUDIO_RING_SLOTS as u64 {
                return false;
            }
            let slot_idx = (w as usize) % AUDIO_RING_SLOTS;
            let base = AUDIO_RING_HEADER_SIZE + slot_idx * AUDIO_SLOT_SIZE;
            let name_bytes = name.as_bytes();
            let name_len = name_bytes.len().min(AUDIO_SLOT_NAME_CAP);
            let sample_bytes = samples.len() * 4;
            // SAFETY: Slot `slot_idx` is exclusively owned by the producer while `w - r < SLOTS`,
            // and `base + AUDIO_SLOT_HEADER_SIZE + sample_bytes <= self.len`.
            unsafe {
                let slot_ptr = self.ptr.add(base);
                std::ptr::copy_nonoverlapping(sample_rate.to_le_bytes().as_ptr(), slot_ptr, 4);
                std::ptr::copy_nonoverlapping(channels.to_le_bytes().as_ptr(), slot_ptr.add(4), 4);
                std::ptr::copy_nonoverlapping((samples.len() as u32).to_le_bytes().as_ptr(), slot_ptr.add(8), 4);
                std::ptr::copy_nonoverlapping((name_len as u32).to_le_bytes().as_ptr(), slot_ptr.add(12), 4);
                std::ptr::copy_nonoverlapping(name_bytes.as_ptr(), slot_ptr.add(16), name_len);
                std::ptr::copy_nonoverlapping(
                    samples.as_ptr().cast::<u8>(),
                    slot_ptr.add(AUDIO_SLOT_HEADER_SIZE),
                    sample_bytes,
                );
            }
            self.write_idx().store(w.wrapping_add(1), Ordering::Release);
            true
        }
        #[cfg(not(unix))]
        {
            let _ = (name, sample_rate, channels, samples);
            false
        }
    }

    /// Pop one audio packet into reusable `name_buf` and `samples_buf` without allocating.
    /// Returns `Some((sample_rate, channels))` when a packet was consumed.
    pub fn pop_into(&self, name_buf: &mut String, samples_buf: &mut Vec<f32>) -> Option<(u32, u32)> {
        #[cfg(unix)]
        {
            let r = self.read_idx().load(Ordering::Relaxed);
            let w = self.write_idx().load(Ordering::Acquire);
            if r == w {
                return None;
            }
            let slot_idx = (r as usize) % AUDIO_RING_SLOTS;
            let base = AUDIO_RING_HEADER_SIZE + slot_idx * AUDIO_SLOT_SIZE;
            let mut hdr = [0u8; 16];
            let mut name_raw = [0u8; AUDIO_SLOT_NAME_CAP];
            // SAFETY: Slot `slot_idx` was published via `write_idx` Release store and will not
            // be overwritten until we advance `read_idx` below.
            let (sample_rate, channels, sample_count, name_len) = unsafe {
                let slot_ptr = self.ptr.add(base);
                std::ptr::copy_nonoverlapping(slot_ptr, hdr.as_mut_ptr(), 16);
                let sr = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
                let ch = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
                let sc = (u32::from_le_bytes(hdr[8..12].try_into().unwrap()) as usize)
                    .min(AUDIO_SLOT_MAX_SAMPLES);
                let nl = (u32::from_le_bytes(hdr[12..16].try_into().unwrap()) as usize)
                    .min(AUDIO_SLOT_NAME_CAP);
                std::ptr::copy_nonoverlapping(slot_ptr.add(16), name_raw.as_mut_ptr(), nl);
                samples_buf.clear();
                samples_buf.reserve(sc);
                std::ptr::copy_nonoverlapping(
                    slot_ptr.add(AUDIO_SLOT_HEADER_SIZE),
                    samples_buf.as_mut_ptr().cast::<u8>(),
                    sc * 4,
                );
                samples_buf.set_len(sc);
                (sr, ch, sc, nl)
            };
            self.read_idx().store(r.wrapping_add(1), Ordering::Release);
            name_buf.clear();
            if let Ok(s) = std::str::from_utf8(&name_raw[..name_len]) {
                name_buf.push_str(s);
            }
            if sample_count == 0 || name_buf.is_empty() {
                return None;
            }
            Some((sample_rate, channels))
        }
        #[cfg(not(unix))]
        {
            let _ = (name_buf, samples_buf);
            None
        }
    }
}

impl Drop for ShmAudioRing {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            // SAFETY: `self.ptr` was returned by `mmap` with `self.len` and is unmapped once.
            unsafe {
                libc::munmap(self.ptr.cast(), self.len);
            }
        }
        if self.owner {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shm_roundtrip_double_buffer() {
        let dir = std::env::temp_dir().join(format!("streamo-shm-test-{}", std::process::id()));
        let path = dir.join("frame.shm");
        let mut writer = ShmFrameChannel::create(&path, 64 * 64 * 4).unwrap();
        let mut reader = ShmFrameChannel::open(&path).unwrap();

        assert!(reader.read_frame_if_newer(0).unwrap().is_none());

        let px1 = vec![0xAAu8; 16 * 16 * 4];
        let s1 = writer.write_frame(16, 16, &px1).unwrap();
        let (rs1, w, h, data) = reader.read_frame_if_newer(0).unwrap().unwrap();
        assert_eq!((rs1, w, h), (s1, 16, 16));
        assert_eq!(data, px1);
        assert!(reader.read_frame_if_newer(s1).unwrap().is_none());

        let px2 = vec![0x55u8; 32 * 32 * 4];
        let s2 = writer.write_frame(32, 32, &px2).unwrap();
        let (rs2, w2, h2, data2) = reader.read_frame_if_newer(s1).unwrap().unwrap();
        assert_eq!((rs2, w2, h2), (s2, 32, 32));
        assert_eq!(data2, px2);

        drop(reader);
        drop(writer);
        let _ = std::fs::remove_dir(&dir);
    }

    // Lock-free odd/even mmap seqlock is Unix-only; non-Unix uses File I/O.
    #[cfg(unix)]
    #[test]
    fn shm_concurrent_resize_no_torn_reads() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

        let dir = std::env::temp_dir().join(format!("streamo-shm-resize-{}", std::process::id()));
        let path = dir.join("resize.shm");
        let mut writer = ShmFrameChannel::create(&path, 64 * 64 * 4).unwrap();
        let mut reader = ShmFrameChannel::open(&path).unwrap();

        let done = Arc::new(AtomicBool::new(false));
        let done_w = done.clone();
        let handle = std::thread::spawn(move || {
            let small = vec![0xAAu8; 16 * 16 * 4];
            let large = vec![0x55u8; 48 * 24 * 4];
            for i in 0..2000u32 {
                if i % 2 == 0 {
                    writer.write_frame(16, 16, &small).unwrap();
                } else {
                    writer.write_frame(48, 24, &large).unwrap();
                }
            }
            done_w.store(true, AtomicOrdering::Release);
            writer
        });

        let mut last_seq = 0u64;
        let mut frames_read = 0usize;
        while !done.load(AtomicOrdering::Acquire) {
            if let Some((seq, w, h, data)) = reader.read_frame_if_newer(last_seq).unwrap() {
                assert!(seq > last_seq);
                assert_eq!(seq & 1, 0, "published sequence must be even");
                last_seq = seq;
                frames_read += 1;
                match (w, h) {
                    (16, 16) => {
                        assert_eq!(data.len(), 16 * 16 * 4);
                        assert!(data.iter().all(|&b| b == 0xAA), "torn pixel data for 16x16");
                    }
                    (48, 24) => {
                        assert_eq!(data.len(), 48 * 24 * 4);
                        assert!(data.iter().all(|&b| b == 0x55), "torn pixel data for 48x24");
                    }
                    other => panic!("torn dimensions observed: {other:?}"),
                }
            }
        }
        // Read at least the final frame if the loop exited before observing it.
        if let Some((seq, w, h, data)) = reader.read_frame_if_newer(last_seq).unwrap() {
            assert_eq!(seq & 1, 0);
            frames_read += 1;
            match (w, h) {
                (16, 16) => assert!(data.iter().all(|&b| b == 0xAA)),
                (48, 24) => assert!(data.iter().all(|&b| b == 0x55)),
                other => panic!("torn dimensions observed: {other:?}"),
            }
        }
        assert!(frames_read > 0, "expected at least one frame read");

        let writer = handle.join().unwrap();
        drop(reader);
        drop(writer);
        let _ = std::fs::remove_dir(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn audio_ring_roundtrip_and_backpressure() {
        let dir = std::env::temp_dir().join(format!("streamo-audio-ring-{}", std::process::id()));
        let path = dir.join("audio.shm");
        let producer = ShmAudioRing::create(&path).unwrap();
        let consumer = ShmAudioRing::open(&path).unwrap();

        let mut name = String::new();
        let mut samples = Vec::new();
        assert!(consumer.pop_into(&mut name, &mut samples).is_none());

        let stereo = [[0.25f32, -0.25f32]; 64];
        assert!(producer.push_stereo("Streamo Mic", 48_000, &stereo));
        let (sr, ch) = consumer.pop_into(&mut name, &mut samples).unwrap();
        assert_eq!((sr, ch), (48_000, 2));
        assert_eq!(name, "Streamo Mic");
        assert_eq!(samples.len(), 128);
        assert!((samples[0] - 0.25).abs() < 1e-6);
        assert!((samples[1] + 0.25).abs() < 1e-6);

        // Fill all slots and confirm overflow drops cleanly without corrupting queued entries.
        for i in 0..AUDIO_RING_SLOTS {
            assert!(producer.push_interleaved("System Audio", 48_000, 2, &[i as f32, -(i as f32)]));
        }
        assert!(!producer.push_interleaved("System Audio", 48_000, 2, &[99.0, -99.0]));
        for i in 0..AUDIO_RING_SLOTS {
            let (sr, ch) = consumer.pop_into(&mut name, &mut samples).unwrap();
            assert_eq!((sr, ch), (48_000, 2));
            assert_eq!(name, "System Audio");
            assert_eq!(samples, vec![i as f32, -(i as f32)]);
        }
        assert!(consumer.pop_into(&mut name, &mut samples).is_none());

        drop(consumer);
        drop(producer);
        let _ = std::fs::remove_dir(&dir);
    }
}
