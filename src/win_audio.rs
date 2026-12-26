//! Captures what the Windows PC is playing (WASAPI loopback).
use crate::{
    audio::{FRAME, Gate, RATE},
    net::Sender,
    proto::Msg,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::TrySendError,
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{Media::Audio::*, System::Com::*};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::Threading::*,
};

struct Event(HANDLE);
impl Drop for Event {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// A capture that lives while `alive`; `on` pauses it.
pub struct WinAudio {
    pub on: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
}

impl WinAudio {
    pub fn start(tx: Sender) -> WinAudio {
        let a = WinAudio { on: Arc::default(), alive: Arc::new(AtomicBool::new(true)) };
        let (on, alive) = (a.on.clone(), a.alive.clone());
        thread::spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
            }
            let run = || alive.load(Ordering::Relaxed) && on.load(Ordering::Relaxed);
            let mut said = false;
            while alive.load(Ordering::Relaxed) {
                if !run() {
                    thread::sleep(Duration::from_millis(100));
                    continue;
                }
                match session(&tx, &run) {
                    Ok(()) => said = false,
                    Err(e) => {
                        // For instance no audio output: try again until one appears.
                        if !std::mem::replace(&mut said, true) {
                            crate::log!("Sound not available: {}", e.message());
                        }
                        thread::sleep(Duration::from_secs(1));
                    }
                }
            }
        });
        a
    }
}

impl Drop for WinAudio {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Relaxed);
    }
}

unsafe fn output(e: &IMMDeviceEnumerator) -> windows::core::Result<(IMMDevice, String)> {
    unsafe {
        let d = e.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
        let p = d.GetId()?;
        let id = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as _));
        Ok((d, id))
    }
}

/// Captures the default output. Ends when the output changes or `run` turns false.
fn session(tx: &Sender, run: &dyn Fn() -> bool) -> windows::core::Result<()> {
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let (device, id) = output(&devices)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let f = WAVEFORMATEX {
            wFormatTag: 1, // PCM
            nChannels: 2,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * FRAME as u32,
            nBlockAlign: FRAME as u16,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        // Windows converts the output's format into ours by itself.
        const FLAGS: u32 = 0x0002_0000 | 0x8000_0000 | 0x0800_0000 | 0x0004_0000;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, FLAGS, 2_000_000, 0, &f, None)?;
        let capture: IAudioCaptureClient = client.GetService()?;
        let ready = Event(CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()));
        client.SetEventHandle(windows::Win32::Foundation::HANDLE(ready.0))?;
        client.Start()?;
        let (mut gate, mut check) = (Gate::default(), Instant::now());
        while run() {
            let mut data = vec![];
            while capture.GetNextPacketSize()? > 0 {
                let (mut p, mut n, mut flags) = (std::ptr::null_mut(), 0, 0);
                capture.GetBuffer(&mut p, &mut n, &mut flags, None, None)?;
                let len = n as usize * FRAME;
                // 2 = silence: the content isn't valid.
                if flags & 2 != 0 || p.is_null() {
                    data.resize(data.len() + len, 0);
                } else {
                    data.extend_from_slice(std::slice::from_raw_parts(p, len));
                }
                capture.ReleaseBuffer(n)?;
            }
            // If the network stalls a moment is lost, but the delay doesn't grow.
            if !data.is_empty()
                && gate.pass(&data)
                && let Err(TrySendError::Disconnected(_)) = tx.try_send(Msg::Audio { data })
            {
                break;
            }
            if check.elapsed() > Duration::from_secs(1) {
                check = Instant::now();
                if output(&devices)?.1 != id {
                    break;
                }
            }
            // Windows tells us when there is sound; in silence we do nothing.
            WaitForSingleObject(ready.0, 200);
        }
        let _ = client.Stop();
        Ok(())
    }
}
