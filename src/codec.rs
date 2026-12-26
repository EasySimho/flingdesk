//! H.264 video with the system's own codecs: VideoToolbox on the Mac, Media Foundation on Windows.
//! They use the graphics card when there is one.
use std::{sync::Arc, thread};

/// BGRA image with no gaps between rows. Cheap to clone: the pixels are shared.
#[derive(Clone)]
pub struct Image {
    pub w: usize,
    pub h: usize,
    pub data: Arc<Vec<u8>>,
}

impl Image {
    pub fn new(w: usize, h: usize, data: Vec<u8>) -> Image {
        Image { w, h, data: Arc::new(data) }
    }
    /// Copies from memory whose rows are `stride` bytes long.
    pub fn from_rows(pool: &mut Pool, src: &[u8], stride: usize, w: usize, h: usize) -> Image {
        pool.image(w, h, |data| {
            for (out, row) in data.chunks_exact_mut(w * 4).zip(src.chunks(stride)) {
                out.copy_from_slice(&row[..w * 4]);
            }
        })
    }
}

/// Reuses the memory of images no longer on screen: asking the system for a fresh 8 MB per frame
/// costs more than filling them.
#[derive(Default)]
pub struct Pool(Vec<Arc<Vec<u8>>>);

impl Pool {
    fn image(&mut self, w: usize, h: usize, fill: impl FnOnce(&mut [u8])) -> Image {
        let n = w * h * 4;
        self.0.retain(|a| a.len() == n);
        let free = self.0.iter_mut().position(|a| Arc::get_mut(a).is_some());
        let mut data = free.map_or_else(|| Arc::new(vec![0; n]), |i| self.0.swap_remove(i));
        fill(Arc::get_mut(&mut data).expect("memory not shared"));
        if self.0.len() < 5 {
            self.0.push(data.clone());
        }
        Image { w, h, data }
    }
}

/// NV12 format (BT.601, 16-235): brightness, then colour at half resolution. Every codec
/// understands it; the conversion is ours, so colours don't depend on the system.
#[derive(Default)]
pub struct Nv12 {
    pub w: usize,
    pub h: usize,
    pub y: Vec<u8>,
    pub uv: Vec<u8>,
}

/// Half of the cores: the others belong to the apps and the network.
fn threads() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| (thread::available_parallelism().map_or(4, |n| n.get()) / 2).clamp(2, 8))
}

impl Nv12 {
    pub fn resize(&mut self, w: usize, h: usize) {
        (self.w, self.h) = (w, h);
        self.y.resize(w * h, 0);
        self.uv.resize(w * h / 2, 0);
    }

    /// Converts `img`, dropping an odd last row or column.
    pub fn fill(&mut self, img: &Image) {
        let (w, h) = (img.w & !1, img.h & !1);
        self.resize(w, h);
        let rows = (h / 2).div_ceil(threads()).max(1);
        thread::scope(|s| {
            let parts = self.y.chunks_mut(rows * 2 * w).zip(self.uv.chunks_mut(rows * w));
            for (n, (y, uv)) in parts.enumerate() {
                let src = &img.data[n * rows * 2 * img.w * 4..];
                s.spawn(move || to_nv12(src, img.w * 4, w, y, uv));
            }
        });
    }

    pub fn to_image(&self, pool: &mut Pool) -> Image {
        pool.image(self.w, self.h, |data| self.write(data))
    }

    fn write(&self, data: &mut [u8]) {
        let w = self.w;
        let rows = (self.h / 2).div_ceil(threads()).max(1);
        thread::scope(|s| {
            let parts =
                data.chunks_mut(rows * 2 * w * 4).zip(self.y.chunks(rows * 2 * w)).zip(self.uv.chunks(rows * w));
            for ((out, y), uv) in parts {
                s.spawn(move || to_bgra(w, y, uv, out));
            }
        });
    }
}

fn to_nv12(src: &[u8], stride: usize, w: usize, y: &mut [u8], uv: &mut [u8]) {
    let luma = |p: &[u8]| ((25 * p[0] as i32 + 129 * p[1] as i32 + 66 * p[2] as i32 + 128) >> 8) as u8 + 16;
    for ((y, uv), src) in y.chunks_exact_mut(w * 2).zip(uv.chunks_exact_mut(w)).zip(src.chunks(stride * 2)) {
        let (y0, y1) = y.split_at_mut(w);
        let (s0, s1) = src.split_at(stride);
        for (o, p) in y0.iter_mut().zip(s0.as_chunks::<4>().0) {
            *o = luma(p);
        }
        for (o, p) in y1.iter_mut().zip(s1.as_chunks::<4>().0) {
            *o = luma(p);
        }
        for ((o, a), b) in uv.as_chunks_mut::<2>().0.iter_mut().zip(s0.as_chunks::<8>().0).zip(s1.as_chunks::<8>().0) {
            let sum = |c: usize| a[c] as i32 + a[c + 4] as i32 + b[c] as i32 + b[c + 4] as i32;
            let (bl, g, r) = (sum(0), sum(1), sum(2));
            o[0] = (((112 * bl - 74 * g - 38 * r + 512) >> 10) + 128) as u8;
            o[1] = (((112 * r - 94 * g - 18 * bl + 512) >> 10) + 128) as u8;
        }
    }
}

fn to_bgra(w: usize, y: &[u8], uv: &[u8], out: &mut [u8]) {
    let lines = out.chunks_exact_mut(w * 8).zip(y.chunks_exact(w * 2)).zip(uv.chunks_exact(w));
    for ((out, y), uv) in lines {
        for (out, y) in out.chunks_exact_mut(w * 4).zip(y.chunks_exact(w)) {
            for ((o, y), c) in
                out.as_chunks_mut::<8>().0.iter_mut().zip(y.as_chunks::<2>().0).zip(uv.as_chunks::<2>().0)
            {
                let (u, v) = (c[0] as i32 - 128, c[1] as i32 - 128);
                let (b, g, r) = (516 * u + 128, -100 * u - 208 * v + 128, 409 * v + 128);
                for (o, y) in o.as_chunks_mut::<4>().0.iter_mut().zip(y) {
                    let l = 298 * (*y as i32 - 16);
                    let px = |c: i32| ((l + c) >> 8).clamp(0, 255) as u8;
                    *o = [px(b), px(g), px(r), 255];
                }
            }
        }
    }
}

/// Units of an Annex B stream, without the 00 00 01 separators.
pub fn nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = vec![];
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i..i + 3] == [0, 0, 1] {
            starts.push(i);
            i += 3;
        } else {
            i += 1;
        }
    }
    let ends = starts.iter().skip(1).copied().chain([data.len()]);
    let cut = starts.iter().zip(ends).map(|(s, e)| {
        let mut n = &data[s + 3..e];
        // The trailing zero belongs to the next separator.
        while let [rest @ .., 0] = n {
            n = rest;
        }
        n
    });
    cut.filter(|n| !n.is_empty()).collect()
}

/// Smallest side of a video: Windows can't encode below this.
pub const MIN: usize = 64;

/// Bits per second: enough to keep text sharp, even in 4K.
pub fn bitrate(w: usize, h: usize) -> u32 {
    ((w * h) as u32).saturating_mul(10).clamp(8_000_000, 50_000_000)
}

#[cfg(target_os = "macos")]
pub use crate::mac_codec::{Decoder, Encoder};
#[cfg(windows)]
pub use crate::win_codec::{Decoder, Encoder};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuses_only_free_memory() {
        let mut p = Pool::default();
        let a = p.image(4, 4, |d| d.fill(1));
        let b = p.image(4, 4, |d| d.fill(2));
        assert!(a.data.iter().all(|v| *v == 1), "an image in use never changes");
        let at = b.data.as_ptr();
        drop(b);
        assert_eq!(p.image(4, 4, |d| d.fill(3)).data.as_ptr(), at);
        assert_eq!(p.image(6, 2, |_| {}).data.len(), 48);
    }
    use std::time::Instant;

    /// Fake page of text that scrolls.
    fn page(w: usize, h: usize, shift: usize) -> Image {
        let mut data = vec![250u8; w * h * 4];
        for y in 0..h {
            let line = (y + shift) / 24;
            if (y + shift) % 24 > 15 {
                continue;
            }
            for x in 40..w.saturating_sub(40) {
                let n = (line * 7919 + x / 11 * 104729) as u32;
                let bits = n.wrapping_mul(2654435761) >> (((y + shift) % 24 / 3 * 3 + x % 11 / 3) % 24);
                if x % 11 < 9 && bits & 1 == 1 && !n.is_multiple_of(7) {
                    data[(y * w + x) * 4..][..3].copy_from_slice(&[40, 30, 30]);
                }
            }
        }
        Image::new(w, h, data)
    }

    /// Mean error per channel, from 0 to 255.
    fn error(a: &Image, b: &Image) -> f64 {
        assert_eq!((a.w & !1, a.h & !1), (b.w, b.h));
        let mut sum = 0u64;
        for y in 0..b.h {
            let (ra, rb) = (&a.data[y * a.w * 4..][..b.w * 4], &b.data[y * b.w * 4..][..b.w * 4]);
            sum += ra.iter().zip(rb).map(|(a, b)| a.abs_diff(*b) as u64).sum::<u64>();
        }
        sum as f64 / (b.w * b.h * 4) as f64
    }

    #[test]
    fn colours_round_trip() {
        let c: [[u8; 4]; 6] = [
            [20, 40, 230, 255],
            [30, 200, 40, 255],
            [220, 60, 30, 255],
            [255; 4],
            [0, 0, 0, 255],
            [128, 128, 128, 255],
        ];
        for k in c {
            let img = Image::new(34, 18, k.repeat(34 * 18));
            let mut n = Nv12::default();
            n.fill(&img);
            let back = n.to_image(&mut Pool::default());
            assert!(back.data[..4].iter().zip(k).all(|(a, b)| a.abs_diff(b) <= 3), "{:?} {k:?}", &back.data[..4]);
        }
    }

    #[test]
    fn splits_the_stream() {
        let d = [0, 0, 0, 1, 0x67, 5, 0, 0, 0, 1, 0x68, 6, 0, 0, 1, 0x65, 0, 0, 3, 1];
        assert_eq!(nals(&d), [&[0x67, 5][..], &[0x68, 6], &[0x65, 0, 0, 3, 1]]);
        assert!(nals(&[]).is_empty() && nals(&[0, 0, 1]).is_empty() && nals(&[1, 2, 3, 4]).is_empty());
    }

    /// Every frame comes out at once, at any size, and one key frame is enough to start over.
    #[test]
    fn one_frame_in_one_frame_out() {
        for (w, h) in [(1280, 720), (641, 401), (1918, 1078), (200, 120), (MIN, MIN)] {
            let mut e = Encoder::new(w & !1, h & !1).unwrap();
            let mut d = Decoder::new().unwrap();
            let mut yuv = Nv12::default();
            for i in 0..6 {
                let p = page(w, h, i * 7);
                yuv.fill(&p);
                let data = e.encode(&yuv, i == 4).unwrap();
                if i == 4 {
                    d = Decoder::new().unwrap();
                }
                let out = d.decode(&data).unwrap().unwrap_or_else(|| panic!("{w}x{h}: frame {i} is late"));
                let err = error(&p, &out.to_image(&mut Pool::default()));
                assert!(err < 25.0, "{w}x{h} frame {i}: error {err:.1}");
            }
        }
        // Damaged data: an error or no image, never a crash.
        let mut d = Decoder::new().unwrap();
        for bad in [&[][..], &[0, 0, 1], &[0, 0, 1, 0x67], &[0, 0, 1, 0x65, 1, 2, 3], &[9; 50]] {
            assert!(!matches!(d.decode(bad), Ok(Some(_))));
        }
    }

    #[test]
    #[ignore]
    fn speed() {
        for (w, h) in [(1920, 1080), (3840, 2160)] {
            let n = 60;
            let pages: Vec<Image> = (0..n).map(|i| page(w, h, i * 20)).collect();
            let (mut e, mut d) = (Encoder::new(w, h).unwrap(), Decoder::new().unwrap());
            let (mut y, mut t, mut bytes, mut err) = (Nv12::default(), [0.0; 4], 0, 0.0);
            let mut pool = Pool::default();
            for p in &pages {
                let s = Instant::now();
                y.fill(p);
                let a = s.elapsed();
                let data = e.encode(&y, false).unwrap();
                let b = s.elapsed();
                let f = d.decode(&data).unwrap().unwrap();
                let c = s.elapsed();
                let img = f.to_image(&mut pool);
                let z = s.elapsed();
                bytes += data.len();
                err += error(p, &img) / n as f64;
                for (t, v) in t.iter_mut().zip([a, b - a, c - b, z - c]) {
                    *t += v.as_secs_f64() * 1000.0 / n as f64;
                }
            }
            println!(
                "SPEED {w}x{h} {}: convert {:.1} encode {:.1} decode {:.1} colours {:.1} ms, {} KB, error {err:.1}",
                e.name(),
                t[0],
                t[1],
                t[2],
                t[3],
                bytes / n / 1000
            );
        }
    }
}
