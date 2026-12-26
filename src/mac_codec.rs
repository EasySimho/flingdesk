//! H.264 encoding and decoding with VideoToolbox.
use crate::codec::{Nv12, bitrate, nals};
use objc2::rc::{Retained, autoreleasepool};
use objc2_core_media::CMTime;
use objc2_foundation::{NSDictionary, NSNumber, NSString};
use std::{ffi::c_void, ptr, sync::Mutex};

type Ref = *const c_void;

#[repr(C)]
struct DecodeCallback {
    f: extern "C" fn(*mut c_void, *mut c_void, i32, u32, Ref, CMTime, CMTime),
    user: *mut c_void,
}

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    fn VTCompressionSessionCreate(
        alloc: Ref,
        w: i32,
        h: i32,
        codec: u32,
        spec: Ref,
        source: Ref,
        data_alloc: Ref,
        cb: extern "C" fn(*mut c_void, *mut c_void, i32, u32, Ref),
        user: *mut c_void,
        out: *mut Ref,
    ) -> i32;
    fn VTCompressionSessionGetPixelBufferPool(s: Ref) -> Ref;
    fn VTCompressionSessionEncodeFrame(
        s: Ref,
        image: Ref,
        at: CMTime,
        duration: CMTime,
        props: Ref,
        source: *mut c_void,
        info: *mut u32,
    ) -> i32;
    fn VTCompressionSessionCompleteFrames(s: Ref, until: CMTime) -> i32;
    fn VTCompressionSessionInvalidate(s: Ref);
    fn VTSessionSetProperty(s: Ref, key: Ref, value: Ref) -> i32;
    fn VTDecompressionSessionCreate(
        alloc: Ref,
        format: Ref,
        spec: Ref,
        attrs: Ref,
        cb: *const DecodeCallback,
        out: *mut Ref,
    ) -> i32;
    fn VTDecompressionSessionDecodeFrame(s: Ref, b: Ref, flags: u32, source: *mut c_void, info: *mut u32) -> i32;
    fn VTDecompressionSessionInvalidate(s: Ref);
    static kVTCompressionPropertyKey_RealTime: Ref;
    static kVTCompressionPropertyKey_ProfileLevel: Ref;
    static kVTProfileLevel_H264_High_AutoLevel: Ref;
    static kVTCompressionPropertyKey_AllowFrameReordering: Ref;
    static kVTCompressionPropertyKey_ExpectedFrameRate: Ref;
    static kVTCompressionPropertyKey_AverageBitRate: Ref;
    static kVTCompressionPropertyKey_MaxKeyFrameInterval: Ref;
    static kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality: Ref;
    static kVTEncodeFrameOptionKey_ForceKeyFrame: Ref;
}
#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    fn CVPixelBufferPoolCreatePixelBuffer(alloc: Ref, pool: Ref, out: *mut Ref) -> i32;
    fn CVPixelBufferLockBaseAddress(b: Ref, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(b: Ref, flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddressOfPlane(b: Ref, plane: usize) -> *mut u8;
    fn CVPixelBufferGetBytesPerRowOfPlane(b: Ref, plane: usize) -> usize;
    fn CVPixelBufferGetWidth(b: Ref) -> usize;
    fn CVPixelBufferGetHeight(b: Ref) -> usize;
    fn CVPixelBufferGetPixelFormatType(b: Ref) -> u32;
    static kCVPixelBufferPixelFormatTypeKey: Ref;
}
#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMSampleBufferGetDataBuffer(b: Ref) -> Ref;
    fn CMSampleBufferGetFormatDescription(b: Ref) -> Ref;
    fn CMBlockBufferGetDataLength(b: Ref) -> usize;
    fn CMBlockBufferCopyDataBytes(b: Ref, at: usize, n: usize, out: *mut u8) -> i32;
    fn CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
        f: Ref,
        i: usize,
        p: *mut *const u8,
        n: *mut usize,
        count: *mut usize,
        len: *mut i32,
    ) -> i32;
    fn CMVideoFormatDescriptionCreateFromH264ParameterSets(
        alloc: Ref,
        n: usize,
        sets: *const *const u8,
        sizes: *const usize,
        len: i32,
        out: *mut Ref,
    ) -> i32;
    fn CMBlockBufferCreateWithMemoryBlock(
        alloc: Ref,
        mem: *mut c_void,
        n: usize,
        mem_alloc: Ref,
        source: Ref,
        at: usize,
        len: usize,
        flags: u32,
        out: *mut Ref,
    ) -> i32;
    fn CMSampleBufferCreateReady(
        alloc: Ref,
        data: Ref,
        format: Ref,
        n: isize,
        timings: isize,
        timing: Ref,
        sizes: isize,
        size: *const usize,
        out: *mut Ref,
    ) -> i32;
}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(r: Ref);
    static kCFAllocatorNull: Ref;
}

/// Reference to release.
struct Owned(Ref);
impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

const NV12: u32 = u32::from_be_bytes(*b"420v");

fn ok(what: &str, r: i32) -> Result<(), String> {
    if r == 0 { Ok(()) } else { Err(format!("{what}: error {r}")) }
}

/// One-entry dictionary; the system's keys are NSStrings.
fn dict(key: Ref, value: &NSNumber) -> Retained<NSDictionary<NSString, NSNumber>> {
    NSDictionary::from_slices(&[unsafe { &*key.cast::<NSString>() }], &[value])
}
fn as_ref<T>(r: &T) -> Ref {
    ptr::from_ref(r).cast()
}

pub struct Encoder {
    session: Ref,
    /// Result of the last frame, written by the function the system calls back.
    out: Box<Mutex<Result<Vec<u8>, String>>>,
    size: (usize, usize),
    n: i64,
}
// SAFETY: the session can be used from any thread, one at a time.
unsafe impl Send for Encoder {}

extern "C" fn encoded(user: *mut c_void, _: *mut c_void, status: i32, _: u32, sample: Ref) {
    let out = unsafe { &*user.cast::<Mutex<Result<Vec<u8>, String>>>() };
    *out.lock().unwrap() =
        ok("encoding", status).and_then(|_| if sample.is_null() { Ok(vec![]) } else { unsafe { annex_b(sample) } });
}

/// Replaces lengths with separators and puts the parameters before key frames.
unsafe fn annex_b(sample: Ref) -> Result<Vec<u8>, String> {
    unsafe {
        let block = CMSampleBufferGetDataBuffer(sample);
        if block.is_null() {
            return Ok(vec![]);
        }
        let mut d = vec![0; CMBlockBufferGetDataLength(block)];
        ok("reading", CMBlockBufferCopyDataBytes(block, 0, d.len(), d.as_mut_ptr()))?;
        let (mut out, mut at, mut key) = (Vec::with_capacity(d.len() + 64), 0, false);
        while at + 4 < d.len() {
            let n = u32::from_be_bytes(d[at..at + 4].try_into().unwrap()) as usize;
            let nal = d.get(at + 4..at + 4 + n).ok_or("truncated frame")?;
            key |= nal.first().is_some_and(|b| b & 31 == 5);
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
            at += 4 + n;
        }
        if key {
            let f = CMSampleBufferGetFormatDescription(sample);
            let mut head = vec![];
            for i in 0..2 {
                let (mut p, mut n) = (ptr::null(), 0);
                let r = CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                    f,
                    i,
                    &mut p,
                    &mut n,
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                ok("parameters", r)?;
                head.extend_from_slice(&[0, 0, 0, 1]);
                head.extend_from_slice(std::slice::from_raw_parts(p, n));
            }
            head.append(&mut out);
            out = head;
        }
        Ok(out)
    }
}

impl Encoder {
    pub fn new(w: usize, h: usize) -> Result<Encoder, String> {
        autoreleasepool(|_| unsafe {
            let out = Box::new(Mutex::new(Ok(vec![])));
            let user = ptr::from_ref(&*out).cast_mut().cast();
            let attrs = dict(kCVPixelBufferPixelFormatTypeKey, &NSNumber::new_u32(NV12));
            let mut s = ptr::null();
            let r = VTCompressionSessionCreate(
                ptr::null(),
                w as i32,
                h as i32,
                u32::from_be_bytes(*b"avc1"),
                ptr::null(),
                as_ref(&*attrs),
                ptr::null(),
                encoded,
                user,
                &mut s,
            );
            ok("encoder", r)?;
            let e = Encoder { session: s, out, size: (w, h), n: 0 };
            let (yes, no) = (NSNumber::new_bool(true), NSNumber::new_bool(false));
            // Properties a given Mac doesn't know can be ignored.
            let set = |k: Ref, v: Ref| VTSessionSetProperty(s, k, v);
            set(kVTCompressionPropertyKey_RealTime, as_ref(&*yes));
            set(kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_High_AutoLevel);
            // No reordering: every frame can be shown as soon as it arrives.
            ok("ordering", set(kVTCompressionPropertyKey_AllowFrameReordering, as_ref(&*no)))?;
            set(kVTCompressionPropertyKey_ExpectedFrameRate, as_ref(&*NSNumber::new_i32(60)));
            set(kVTCompressionPropertyKey_AverageBitRate, as_ref(&*NSNumber::new_u32(bitrate(w, h))));
            set(kVTCompressionPropertyKey_MaxKeyFrameInterval, as_ref(&*NSNumber::new_i32(1_000_000)));
            set(kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality, as_ref(&*yes));
            Ok(e)
        })
    }

    pub fn name(&self) -> String {
        "VideoToolbox".into()
    }

    /// Empty if the encoder skipped the frame.
    pub fn encode(&mut self, img: &Nv12, key: bool) -> Result<Vec<u8>, String> {
        if (img.w, img.h) != self.size {
            return Err("size changed".into());
        }
        autoreleasepool(|_| unsafe {
            let mut b = ptr::null();
            let pool = VTCompressionSessionGetPixelBufferPool(self.session);
            ok("memory", CVPixelBufferPoolCreatePixelBuffer(ptr::null(), pool, &mut b))?;
            let b = Owned(b);
            ok("memory", CVPixelBufferLockBaseAddress(b.0, 0))?;
            for (plane, src) in [&img.y, &img.uv].into_iter().enumerate() {
                let (p, stride) =
                    (CVPixelBufferGetBaseAddressOfPlane(b.0, plane), CVPixelBufferGetBytesPerRowOfPlane(b.0, plane));
                for (i, row) in src.chunks_exact(img.w).enumerate() {
                    ptr::copy_nonoverlapping(row.as_ptr(), p.add(i * stride), img.w);
                }
            }
            CVPixelBufferUnlockBaseAddress(b.0, 0);
            self.n += 1;
            let force = key.then(|| dict(kVTEncodeFrameOptionKey_ForceKeyFrame, &NSNumber::new_bool(true)));
            let at = CMTime::new(self.n, 60);
            let r = VTCompressionSessionEncodeFrame(
                self.session,
                b.0,
                at,
                CMTime::new(1, 60),
                force.as_ref().map_or(ptr::null(), |d| as_ref(&**d)),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            ok("encoding", r)?;
            ok("encoding", VTCompressionSessionCompleteFrames(self.session, at))?;
            std::mem::replace(&mut *self.out.lock().unwrap(), Ok(vec![]))
        })
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // After Invalidate, `out` is no longer used.
        unsafe {
            VTCompressionSessionInvalidate(self.session);
            CFRelease(self.session);
        }
    }
}

type Decoded = Mutex<Result<Option<Nv12>, String>>;

pub struct Decoder {
    session: Ref,
    format: Owned,
    params: (Vec<u8>, Vec<u8>),
    out: Box<Decoded>,
}
// SAFETY: same as Encoder.
unsafe impl Send for Decoder {}

extern "C" fn decoded(user: *mut c_void, _: *mut c_void, status: i32, _: u32, img: Ref, _: CMTime, _: CMTime) {
    let out = unsafe { &*user.cast::<Decoded>() };
    *out.lock().unwrap() =
        ok("decoding", status).and_then(|_| if img.is_null() { Ok(None) } else { unsafe { read(img) }.map(Some) });
}

unsafe fn read(b: Ref) -> Result<Nv12, String> {
    unsafe {
        if CVPixelBufferGetPixelFormatType(b) != NV12 {
            return Err("unexpected format".into());
        }
        ok("reading", CVPixelBufferLockBaseAddress(b, 1))?;
        let (w, h) = (CVPixelBufferGetWidth(b) & !1, CVPixelBufferGetHeight(b) & !1);
        let plane = |i: usize, rows: usize| {
            let (p, stride) = (CVPixelBufferGetBaseAddressOfPlane(b, i), CVPixelBufferGetBytesPerRowOfPlane(b, i));
            let mut v = Vec::with_capacity(w * rows);
            for r in 0..rows {
                v.extend_from_slice(std::slice::from_raw_parts(p.add(r * stride), w));
            }
            v
        };
        let img = Nv12 { w, h, y: plane(0, h), uv: plane(1, h / 2) };
        CVPixelBufferUnlockBaseAddress(b, 1);
        Ok(img)
    }
}

impl Decoder {
    pub fn new() -> Result<Decoder, String> {
        Ok(Decoder {
            session: ptr::null(),
            format: Owned(ptr::null()),
            params: Default::default(),
            out: Box::new(Mutex::new(Ok(None))),
        })
    }

    fn close(&mut self) {
        if !self.session.is_null() {
            unsafe {
                VTDecompressionSessionInvalidate(self.session);
                CFRelease(self.session);
            }
            self.session = ptr::null();
        }
    }

    fn open(&mut self, sps: &[u8], pps: &[u8]) -> Result<(), String> {
        self.close();
        self.params = Default::default();
        unsafe {
            let (sets, sizes) = ([sps.as_ptr(), pps.as_ptr()], [sps.len(), pps.len()]);
            let mut f = ptr::null();
            let r = CMVideoFormatDescriptionCreateFromH264ParameterSets(
                ptr::null(),
                2,
                sets.as_ptr(),
                sizes.as_ptr(),
                4,
                &mut f,
            );
            ok("parameters", r)?;
            self.format = Owned(f);
            let cb = DecodeCallback { f: decoded, user: ptr::from_ref(&*self.out).cast_mut().cast() };
            let attrs = dict(kCVPixelBufferPixelFormatTypeKey, &NSNumber::new_u32(NV12));
            let mut s = ptr::null();
            ok("decoder", VTDecompressionSessionCreate(ptr::null(), f, ptr::null(), as_ref(&*attrs), &cb, &mut s))?;
            self.session = s;
        }
        self.params = (sps.to_vec(), pps.to_vec());
        Ok(())
    }

    pub fn decode(&mut self, data: &[u8]) -> Result<Option<Nv12>, String> {
        autoreleasepool(|_| {
            let (mut sps, mut pps, mut frame) = (None, None, vec![]);
            for n in nals(data) {
                match n[0] & 31 {
                    7 => sps = Some(n),
                    8 => pps = Some(n),
                    1 | 5 => {
                        frame.extend_from_slice(&(n.len() as u32).to_be_bytes());
                        frame.extend_from_slice(n);
                    }
                    _ => {}
                }
            }
            if let (Some(s), Some(p)) = (sps, pps)
                && (self.session.is_null() || self.params.0 != s || self.params.1 != p)
            {
                self.open(s, p)?;
            }
            if frame.is_empty() {
                return Ok(None);
            }
            if self.session.is_null() {
                return Err("a key frame is missing".into());
            }
            unsafe {
                let (n, mut block, mut sample) = (frame.len(), ptr::null(), ptr::null());
                let r = CMBlockBufferCreateWithMemoryBlock(
                    ptr::null(),
                    frame.as_mut_ptr().cast(),
                    n,
                    kCFAllocatorNull,
                    ptr::null(),
                    0,
                    n,
                    0,
                    &mut block,
                );
                ok("data", r)?;
                let block = Owned(block);
                let r = CMSampleBufferCreateReady(
                    ptr::null(),
                    block.0,
                    self.format.0,
                    1,
                    0,
                    ptr::null(),
                    1,
                    &n,
                    &mut sample,
                );
                ok("data", r)?;
                let sample = Owned(sample);
                *self.out.lock().unwrap() = Ok(None);
                // Without flags, decoding is done when the function returns.
                let r = VTDecompressionSessionDecodeFrame(self.session, sample.0, 0, ptr::null_mut(), ptr::null_mut());
                ok("decoding", r)?;
            }
            std::mem::replace(&mut *self.out.lock().unwrap(), Ok(None))
        })
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.close();
    }
}
