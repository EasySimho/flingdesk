//! H.264 encoding and decoding with Media Foundation.
use crate::codec::{Nv12, bitrate, nals};
use std::{
    mem::ManuallyDrop,
    ptr,
    sync::Once,
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC},
    Win32::{
        Graphics::{Direct3D::D3D_DRIVER_TYPE_HARDWARE, Direct3D11::*},
        Media::MediaFoundation::*,
        System::Com::*,
        System::Variant::VARIANT,
    },
    core::{Interface, Result},
};

fn init() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let _ = CoIncrementMTAUsage();
        let _ = MFStartup(MF_VERSION, 1);
    });
}

fn text(e: windows::core::Error) -> String {
    format!("{} ({:#x})", e.message(), e.code().0)
}

fn video_type(sub: &windows::core::GUID) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, sub)?;
        Ok(t)
    }
}

fn sample(size: u32, fill: impl FnOnce(&mut [u8])) -> Result<IMFSample> {
    unsafe {
        let b = MFCreateMemoryBuffer(size.max(1))?;
        let mut p = ptr::null_mut();
        b.Lock(&mut p, None, None)?;
        fill(std::slice::from_raw_parts_mut(p, size as usize));
        b.Unlock()?;
        b.SetCurrentLength(size)?;
        let s = MFCreateSample()?;
        s.AddBuffer(&b)?;
        Ok(s)
    }
}

/// Memory for a result. It must look empty: if it seems full already, decoding fails.
fn empty(size: u32) -> Result<IMFSample> {
    unsafe {
        let s = MFCreateSample()?;
        s.AddBuffer(&MFCreateMemoryBuffer(size.max(1))?)?;
        Ok(s)
    }
}

/// Takes a result; `None` if the component is waiting for more data.
fn output(t: &IMFTransform) -> Result<Option<IMFSample>> {
    unsafe {
        let info = t.GetOutputStreamInfo(0)?;
        // 0x100 and 0x200: the component provides the memory.
        let own = info.dwFlags & 0x300 == 0;
        let mut o = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(if own { Some(empty(info.cbSize)?) } else { None }),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let r = t.ProcessOutput(0, &mut o, &mut 0);
        let [o] = o;
        let s = ManuallyDrop::into_inner(o.pSample);
        drop(ManuallyDrop::into_inner(o.pEvents));
        match r {
            Ok(()) => Ok(s),
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(None),
            Err(e) => Err(e),
        }
    }
}

fn bytes<R>(s: &IMFSample, f: impl FnOnce(&[u8]) -> R) -> Result<R> {
    unsafe {
        let b = s.ConvertToContiguousBuffer()?;
        let (mut p, mut n) = (ptr::null_mut(), 0);
        b.Lock(&mut p, None, Some(&mut n))?;
        let r = f(std::slice::from_raw_parts(p, n as usize));
        b.Unlock()?;
        Ok(r)
    }
}

pub struct Encoder {
    t: IMFTransform,
    /// Graphics card encoders use events to say when they are ready.
    events: Option<IMFMediaEventGenerator>,
    need: u32,
    api: Option<ICodecAPI>,
    name: String,
    size: (usize, usize),
    n: i64,
    /// The next frame must be a key frame: nobody received the trial one.
    fresh: bool,
}

impl Encoder {
    pub fn new(w: usize, h: usize) -> std::result::Result<Encoder, String> {
        init();
        let mut last = String::from("Windows has no H.264 encoder");
        for flags in [MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SYNCMFT] {
            for a in list(flags | MFT_ENUM_FLAG_SORTANDFILTER).map_err(text)? {
                // Actually try it: some cards accept the settings and then fail.
                let r = Self::open(&a, w, h).map_err(text).and_then(|mut e| {
                    let mut img = Nv12::default();
                    img.resize(w, h);
                    img.uv.fill(128);
                    let d = e.encode(&img, true)?;
                    e.fresh = true;
                    if d.is_empty() { Err("the encoder holds on to frames".into()) } else { Ok(e) }
                });
                match r {
                    Ok(e) => return Ok(e),
                    Err(e) => last = e,
                }
            }
        }
        Err(last)
    }

    fn open(a: &IMFActivate, w: usize, h: usize) -> Result<Encoder> {
        unsafe {
            let t: IMFTransform = a.ActivateObject()?;
            let mut events = None;
            if let Ok(at) = t.GetAttributes() {
                if at.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                    at.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                    events = Some(t.cast()?);
                }
                let _ = at.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            let api: Option<ICodecAPI> = t.cast().ok();
            // What a component doesn't know can be ignored.
            let set = |k, v: VARIANT| api.as_ref().map(|a| a.SetValue(k, &v));
            let rate = bitrate(w, h);
            set(&CODECAPI_AVLowLatencyMode, true.into());
            set(&CODECAPI_AVEncCommonRateControlMode, (eAVEncCommonRateControlMode_CBR.0 as u32).into());
            set(&CODECAPI_AVEncCommonMeanBitRate, rate.into());
            set(&CODECAPI_AVEncMPVDefaultBPictureCount, 0u32.into());
            set(&CODECAPI_AVEncMPVGOPSize, 100_000u32.into());
            let size = (w as u64) << 32 | h as u64;
            let out = video_type(&MFVideoFormat_H264)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, rate)?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, 100)?; // High
            let input = video_type(&MFVideoFormat_NV12)?;
            for t in [&out, &input] {
                t.SetUINT64(&MF_MT_FRAME_SIZE, size)?;
                t.SetUINT64(&MF_MT_FRAME_RATE, 60 << 32 | 1)?;
                t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, 1 << 32 | 1)?;
                t.SetUINT32(&MF_MT_INTERLACE_MODE, 2)?; // progressive
            }
            t.SetOutputType(0, &out, 0)?;
            t.SetInputType(0, &input, 0)?;
            t.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            t.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            let mut p = windows::core::PWSTR::null();
            let mut n = 0;
            let name = match a.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut p, &mut n) {
                Ok(()) => {
                    let s = p.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(p.0 as _));
                    s
                }
                Err(_) => "Media Foundation".into(),
            };
            Ok(Encoder { t, events, need: 0, api, name, size: (w, h), n: 0, fresh: false })
        }
    }

    pub fn name(&self) -> String {
        self.name.clone()
    }

    /// Waits for the component to ask for (`true`) or deliver (`false`) something.
    fn wait(&mut self, input: bool) -> std::result::Result<(), String> {
        let Some(ev) = &self.events else { return Ok(()) };
        let start = Instant::now();
        loop {
            if input && self.need > 0 {
                self.need -= 1;
                return Ok(());
            }
            match unsafe { ev.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(e) => {
                    let kind = unsafe { e.GetType() }.map_err(text)?;
                    if kind == METransformNeedInput.0 as u32 {
                        self.need += 1;
                    } else if kind == METransformHaveOutput.0 as u32 && !input {
                        return Ok(());
                    }
                }
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => {
                    if start.elapsed() > Duration::from_millis(500) {
                        return Err("the encoder doesn't respond".into());
                    }
                    thread::sleep(Duration::from_micros(200));
                }
                Err(e) => return Err(text(e)),
            }
        }
    }

    /// Empty if the encoder held on to the frame.
    pub fn encode(&mut self, img: &Nv12, key: bool) -> std::result::Result<Vec<u8>, String> {
        if (img.w, img.h) != self.size {
            return Err("size changed".into());
        }
        if (std::mem::take(&mut self.fresh) || key)
            && let Some(a) = &self.api
        {
            let _ = unsafe { a.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &1u32.into()) };
        }
        self.wait(true)?;
        let n = img.y.len();
        let s = sample((n + img.uv.len()) as u32, |b| {
            b[..n].copy_from_slice(&img.y);
            b[n..].copy_from_slice(&img.uv);
        });
        let r = s.and_then(|s| unsafe {
            s.SetSampleTime(self.n * 10_000_000 / 60)?;
            s.SetSampleDuration(10_000_000 / 60)?;
            self.t.ProcessInput(0, &s, 0)
        });
        r.map_err(text)?;
        self.n += 1;
        self.wait(false)?;
        let Some(s) = self.take()? else { return Ok(vec![]) };
        let mut d = bytes(&s, |b| b.to_vec()).map_err(text)?;
        let kinds: Vec<u8> = nals(&d).iter().map(|n| n[0] & 31).collect();
        if kinds.contains(&5) && !kinds.contains(&7) {
            // Some components deliver the parameters separately.
            let mut head = [0u8; 512];
            let mut n = 0;
            let r = unsafe {
                self.t
                    .GetOutputCurrentType(0)
                    .and_then(|t| t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut head, Some(&mut n)))
            };
            r.map_err(text)?;
            let mut all = head[..n as usize].to_vec();
            all.append(&mut d);
            d = all;
        }
        Ok(d)
    }

    fn take(&mut self) -> std::result::Result<Option<IMFSample>, String> {
        for _ in 0..3 {
            match output(&self.t) {
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => unsafe {
                    let t = self.t.GetOutputAvailableType(0, 0).map_err(text)?;
                    self.t.SetOutputType(0, &t, 0).map_err(text)?;
                    self.wait(false)?;
                },
                r => return r.map_err(text),
            }
        }
        Err("unstable format".into())
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.t.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.t.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            // Frees the graphics card right away: it only allows a limited number of encoders.
            if let Ok(s) = self.t.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
        }
    }
}

/// Graphics card used for decoding, with a copy of the image the processor can read.
struct Gpu {
    manager: IMFDXGIDeviceManager,
    device: ID3D11Device,
    copy: Option<(ID3D11Texture2D, u32, u32)>,
}

impl Gpu {
    /// Reads the result. Media Foundation's generic function is eight times slower.
    fn read(&mut self, s: &IMFSample, w: usize, h: usize) -> Result<Option<Nv12>> {
        unsafe {
            let b: IMFDXGIBuffer = s.GetBufferByIndex(0)?.cast()?;
            let mut p = ptr::null_mut();
            b.GetResource(&ID3D11Texture2D::IID, &mut p)?;
            let tex = ID3D11Texture2D::from_raw(p);
            let mut d = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut d);
            if d.Format != DXGI_FORMAT_NV12 || w > d.Width as usize || h > d.Height as usize || w == 0 || h == 0 {
                return Ok(None);
            }
            if self.copy.as_ref().is_none_or(|c| (c.1, c.2) != (d.Width, d.Height)) {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: d.Width,
                    Height: d.Height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: d.Format,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_STAGING,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    ..Default::default()
                };
                let mut t = None;
                self.device.CreateTexture2D(&desc, None, Some(&mut t))?;
                self.copy = t.map(|t| (t, d.Width, d.Height));
            }
            let copy = &self.copy.as_ref().unwrap().0;
            let ctx = self.device.GetImmediateContext()?;
            ctx.CopySubresourceRegion(copy, 0, 0, 0, 0, &tex, b.GetSubresourceIndex()?, None);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(copy, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            let (stride, rows) = (m.RowPitch as usize, d.Height as usize);
            let all = std::slice::from_raw_parts(m.pData.cast::<u8>(), stride * (rows + rows / 2));
            let img = planes(all, stride, rows, w, h);
            ctx.Unmap(copy, 0);
            Ok(img)
        }
    }
}

/// Copies the two parts of an NV12 image, removing the gaps between rows.
fn planes(b: &[u8], stride: usize, rows: usize, w: usize, h: usize) -> Option<Nv12> {
    // Sizes come from the network: never read outside the memory.
    if w == 0 || h == 0 || stride < w || b.len() < stride * rows + stride * (h / 2) {
        return None;
    }
    let plane = |at: usize, rows: usize| {
        let mut v = Vec::with_capacity(w * rows);
        b[at..].chunks(stride).take(rows).for_each(|r| v.extend_from_slice(&r[..w]));
        v
    };
    Some(Nv12 { w, h, y: plane(0, h), uv: plane(stride * rows, h / 2) })
}

/// Graphics card to decode with.
fn graphics() -> Result<Gpu> {
    unsafe {
        let mut device = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            Default::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
        let device: ID3D11Device = device.unwrap();
        // Several threads use it: ours and the decoder's.
        let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        let (mut token, mut m) = (0, None);
        MFCreateDXGIDeviceManager(&mut token, &mut m)?;
        let m: IMFDXGIDeviceManager = m.unwrap();
        m.ResetDevice(&device, token)?;
        Ok(Gpu { manager: m, device, copy: None })
    }
}

fn list(flags: MFT_ENUM_FLAG) -> Result<Vec<IMFActivate>> {
    unsafe {
        let kind = |g| MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: g };
        let (mut p, mut n) = (ptr::null_mut::<Option<IMFActivate>>(), 0);
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            Some(&kind(MFVideoFormat_NV12)),
            Some(&kind(MFVideoFormat_H264)),
            &mut p,
            &mut n,
        )?;
        let v = (0..n as usize).filter_map(|i| p.add(i).read()).collect();
        CoTaskMemFree(Some(p.cast()));
        Ok(v)
    }
}

pub struct Decoder {
    t: IMFTransform,
    gpu: Option<Gpu>,
    /// Width, height and rows in memory; then the visible size.
    layout: Option<(usize, usize, usize, usize)>,
    started: bool,
    n: i64,
}
// SAFETY: Microsoft's decoder works from any thread, one at a time.
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new() -> std::result::Result<Decoder, String> {
        init();
        Self::open(true).or_else(|_| Self::open(false)).map_err(text)
    }

    fn open(gpu: bool) -> Result<Decoder> {
        unsafe {
            let t: IMFTransform = CoCreateInstance(&CMSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?;
            if let Ok(a) = t.cast::<ICodecAPI>() {
                let _ = a.SetValue(&CODECAPI_AVLowLatencyMode, &true.into());
            }
            if let Ok(a) = t.GetAttributes() {
                let _ = a.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            let gpu = if gpu { Some(graphics()?) } else { None };
            if let Some(g) = &gpu {
                t.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, g.manager.as_raw() as usize)?;
            }
            let i = video_type(&MFVideoFormat_H264)?;
            i.SetUINT32(&MF_MT_INTERLACE_MODE, 2)?;
            t.SetInputType(0, &i, 0)?;
            let mut d = Decoder { t, gpu, layout: None, started: false, n: 0 };
            d.choose()?;
            d.layout = None;
            d.t.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            Ok(d)
        }
    }

    /// Picks NV12 as output and reads its sizes.
    fn choose(&mut self) -> Result<()> {
        unsafe {
            for i in 0.. {
                let t = self.t.GetOutputAvailableType(0, i)?;
                if t.GetGUID(&MF_MT_SUBTYPE)? != MFVideoFormat_NV12 {
                    continue;
                }
                self.t.SetOutputType(0, &t, 0)?;
                let size = t.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                let (w, h) = ((size >> 32) as usize, size as u32 as usize);
                let stride = t.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(w, |s| s as usize);
                let mut a = [0u8; size_of::<MFVideoArea>()];
                let (vw, vh) = match t.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut a, None) {
                    Ok(()) => {
                        let a = a.as_ptr().cast::<MFVideoArea>().read_unaligned();
                        (a.Area.cx as usize, a.Area.cy as usize)
                    }
                    Err(_) => (w, h),
                };
                self.layout = Some((stride, h, vw.min(w) & !1, vh.min(h) & !1));
                return Ok(());
            }
            unreachable!()
        }
    }

    pub fn decode(&mut self, data: &[u8]) -> std::result::Result<Option<Nv12>, String> {
        let kinds: Vec<u8> = nals(data).iter().map(|n| n[0] & 31).collect();
        if !kinds.iter().any(|k| matches!(k, 1 | 5)) {
            return Ok(None);
        }
        if !self.started && !(kinds.contains(&5) && kinds.contains(&7)) {
            return Err("a key frame is missing".into());
        }
        self.started = true;
        self.run(data).map_err(text)
    }

    fn run(&mut self, data: &[u8]) -> Result<Option<Nv12>> {
        let s = sample(data.len() as u32, |b| b.copy_from_slice(data))?;
        unsafe {
            s.SetSampleTime(self.n * 10_000_000 / 60)?;
            self.n += 1;
            self.t.ProcessInput(0, &s, 0)?;
        }
        let mut last = None;
        loop {
            match output(&self.t) {
                Ok(Some(s)) => last = Some(s),
                Ok(None) => break,
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.choose()?,
                Err(e) => return Err(e),
            }
        }
        let (Some(s), Some((stride, rows, w, h))) = (last, self.layout) else { return Ok(None) };
        if let Some(g) = &mut self.gpu
            && let Ok(Some(i)) = g.read(&s, w, h)
        {
            return Ok(Some(i));
        }
        bytes(&s, |b| planes(b, stride, rows, w, h))
    }
}
