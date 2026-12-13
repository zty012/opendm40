//! Two boot image slots in one preallocated SPI FAT file. Updates write only
//! the inactive slot, with its checksummed header last. Reset commits a
//! header with no image. Replacing an image never edits the FAT or directory.

use crate::calbackup::{self, crc32, crc32_upd};
use crate::diskbuf::{blocks, BLK};
use crate::msc::BlockDevice;

const W: usize = crate::lcd::W as usize;
const H: usize = crate::lcd::H as usize;
const BMP_ROW: usize = (W * 3).next_multiple_of(4);
const BMP_BYTES: u32 = (BMP_ROW * H) as u32;
const BMP_HEADER: usize = 54;
pub const MAX_BMP: u32 = BMP_BYTES + 4096;

const PIXELS: usize = (W * H * 2).div_ceil(BLK);
const SLOT_BLOCKS: usize = PIXELS + 1;
const BLOCKS: usize = 2 * SLOT_BLOCKS;
const SIZE: u32 = (BLOCKS * BLK) as u32;
const NAME: [u8; 11] = *b"_BOOTIMGBIN";
const MAGIC: &[u8; 4] = b"DBI1";
const IMAGE: u32 = (W * H * 2) as u32;
const HEAD: usize = 20;

pub type Read<'a> = dyn FnMut(u32, &mut [u8]) -> bool + 'a;

/// Validated BI_RGB, 24-bit BMP. File storage order may be bottom-up or top-down.
pub struct Bmp {
    offset: u32,
    bottom_up: bool,
}

fn word(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

impl Bmp {
    pub fn parse(size: u32, read: &mut Read<'_>) -> Option<Self> {
        let mut b = [0; BMP_HEADER];
        if !(BMP_HEADER as u32 + BMP_BYTES..=MAX_BMP).contains(&size) || !read(0, &mut b) {
            return None;
        }
        let offset = word(&b, 10);
        let dib = word(&b, 14);
        let height = word(&b, 22) as i32;
        if &b[..2] != b"BM" || word(&b, 2) != size || dib < 40 || dib > offset.saturating_sub(14)
            || offset.checked_add(BMP_BYTES)? > size || word(&b, 18) != W as u32
            || height.unsigned_abs() != H as u32
            || b[26..30] != [1, 0, 24, 0] || word(&b, 30) != 0
            || !matches!(word(&b, 34), 0 | BMP_BYTES)
        {
            return None;
        }
        Some(Self { offset, bottom_up: height > 0 })
    }

    fn row(&self, y: usize, read: &mut Read<'_>, out: &mut [u8; BMP_ROW]) -> bool {
        let row = if self.bottom_up { H - 1 - y } else { y };
        read(self.offset + (row * BMP_ROW) as u32, out)
    }
}

struct Blank;
impl calbackup::Source for Blank {
    fn size(&self) -> u32 { SIZE }
    fn fill(&self, _: u32, out: &mut [u8]) { out.fill(0xff); }
}

pub struct Store {
    blocks: [u16; BLOCKS],
    base: u32,
}

#[derive(Clone, Copy)]
struct Header {
    seq: u32,
    image: Option<u32>,
}

impl Header {
    fn parse(b: &[u8]) -> Option<Self> {
        if &b[..4] != MAGIC || word(b, 16) != crc32(&b[..16]) {
            return None;
        }
        let image = match (word(b, 8), word(b, 12)) {
            (0, 0) => None,
            (IMAGE, crc) => Some(crc),
            _ => return None,
        };
        Some(Self { seq: word(b, 4), image })
    }
}

impl Store {
    pub fn locate(dev: &mut dyn BlockDevice) -> Option<Self> {
        let mut blocks = [0; BLOCKS];
        let (base, spc, size, n) = calbackup::chain_of(dev, &NAME, &mut blocks)?;
        (spc == 1 && size == SIZE && n == BLOCKS).then_some(Self { blocks, base })
    }

    /// Call only after the upload's staged data is pinned in the FAT.
    pub fn create(dev: &mut dyn BlockDevice) -> Option<Self> {
        calbackup::create_file(dev, NAME, &Blank);
        Self::locate(dev)
    }

    fn lba(&self, slot: usize, block: usize) -> u32 {
        self.base + self.blocks[slot * SLOT_BLOCKS + block] as u32 - 2
    }

    fn headers(&self, dev: &mut dyn BlockDevice) -> [Option<Header>; 2] {
        let [buf, _, _] = blocks();
        core::array::from_fn(|i| dev.read_block(self.lba(i, 0), buf).then(|| Header::parse(buf)).flatten())
    }

    fn pixels(&self, dev: &mut dyn BlockDevice, slot: usize, crc: u32, emit: &mut dyn FnMut(u16)) -> bool {
        let [buf, _, _] = blocks();
        let mut c = !0;
        for i in 0..PIXELS {
            if !dev.read_block(self.lba(slot, i + 1), buf) {
                return false;
            }
            let n = (IMAGE as usize - i * BLK).min(BLK);
            c = crc32_upd(c, &buf[..n]);
            for p in buf[..n].chunks_exact(2) {
                emit(u16::from_le_bytes([p[0], p[1]]));
            }
            crate::wdt::kick_if_feeding();
        }
        !c == crc
    }

    fn ordered(&self, dev: &mut dyn BlockDevice) -> [(usize, Option<Header>); 2] {
        let [a, b] = self.headers(dev);
        let mut heads = [(0, a), (1, b)];
        if b.is_some_and(|b| a.is_none_or(|a| crate::setfile::newer(b.seq, a.seq))) {
            heads.swap(0, 1);
        }
        heads
    }

    /// Start a full-screen write for each candidate. A bad candidate is
    /// overwritten by the older image (or by the caller's default splash).
    pub fn draw(&self, dev: &mut dyn BlockDevice, mut start: impl FnMut(), mut pixel: impl FnMut(u16)) -> bool {
        for (slot, head) in self.ordered(dev) {
            let Some(head) = head else { continue };
            let Some(crc) = head.image else { return false };
            start();
            if self.pixels(dev, slot, crc, &mut pixel) {
                return true;
            }
        }
        false
    }

    fn active(&self, dev: &mut dyn BlockDevice) -> Option<(usize, Header)> {
        self.ordered(dev).into_iter().find_map(|(slot, head)| {
            let head = head?;
            head.image.is_none_or(|crc| self.pixels(dev, slot, crc, &mut |_| {})).then_some((slot, head))
        })
    }

    fn commit(&self, dev: &mut dyn BlockDevice, slot: usize, seq: u32, image: Option<u32>) -> bool {
        let [buf, verify, _] = blocks();
        buf.fill(0xff);
        buf[..4].copy_from_slice(MAGIC);
        buf[4..8].copy_from_slice(&seq.to_le_bytes());
        buf[8..12].copy_from_slice(&image.map_or(0, |_| IMAGE).to_le_bytes());
        buf[12..16].copy_from_slice(&image.unwrap_or(0).to_le_bytes());
        let crc = crc32(&buf[..16]);
        buf[16..HEAD].copy_from_slice(&crc.to_le_bytes());
        self.write(dev, slot, 0, buf, verify)
    }

    fn write(&self, dev: &mut dyn BlockDevice, slot: usize, block: usize, data: &[u8; BLK], verify: &mut [u8; BLK]) -> bool {
        let lba = self.lba(slot, block);
        let ok = dev.write_block(lba, data) && crate::fatren::verify(dev, lba, data, verify);
        crate::wdt::kick_if_feeding();
        ok
    }

    pub fn reset(&self, dev: &mut dyn BlockDevice) -> bool {
        match self.active(dev) {
            Some((slot, Header { seq, image: Some(_) })) => self.commit(dev, 1 - slot, seq.wrapping_add(1), None),
            _ => true,
        }
    }

    #[inline(never)]
    pub fn save(&self, dev: &mut dyn BlockDevice, bmp: Bmp, read: &mut Read<'_>) -> bool {
        let (slot, seq) = self.active(dev).map_or((0, 0), |(slot, head)| (1 - slot, head.seq.wrapping_add(1)));
        let [buf, verify, scratch] = blocks();
        let row: &mut [u8; BMP_ROW] = (&mut scratch[..BMP_ROW]).try_into().unwrap();
        let mut block = 1;
        let mut used = 0;
        let mut crc = !0;
        for y in 0..H {
            if !bmp.row(y, read, row) {
                return false;
            }
            for p in row.chunks_exact(3).take(W) {
                let rgb = ((p[2] as u16 & 0xf8) << 8) | ((p[1] as u16 & 0xfc) << 3) | (p[0] as u16 >> 3);
                buf[used..used + 2].copy_from_slice(&rgb.to_le_bytes());
                used += 2;
                if used == BLK {
                    if !self.write(dev, slot, block, buf, verify) {
                        return false;
                    }
                    crc = crc32_upd(crc, buf);
                    block += 1;
                    used = 0;
                }
            }
        }
        if used != 0 {
            buf[used..].fill(0xff);
            if !self.write(dev, slot, block, buf, verify) {
                return false;
            }
            crc = crc32_upd(crc, &buf[..used]);
        }
        self.commit(dev, slot, seq, Some(!crc))
    }
}
