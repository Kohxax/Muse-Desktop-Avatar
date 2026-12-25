use std::{
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread,
    time::Duration,
};
use windows::Win32::{
    Media::Audio::{
        Endpoints::IAudioMeterInformation, IMMDeviceEnumerator, MMDeviceEnumerator, eConsole,
        eRender,
    },
    System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize},
};

/// Lightweight, read-only system output peak meter using Windows Core Audio (`IAudioMeterInformation`).
/// Never opens a capture/loopback stream and never reads or stores audio samples—only the scalar peak (0.0..=1.0).
pub struct AudioMeter {
    enabled: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    peak_bits: Arc<AtomicU32>,
    wake: Arc<(Mutex<()>, Condvar)>,
}

impl AudioMeter {
    pub fn new(initial_enabled: bool) -> Self {
        let enabled = Arc::new(AtomicBool::new(initial_enabled));
        let stop = Arc::new(AtomicBool::new(false));
        let peak_bits = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        let wake = Arc::new((Mutex::new(()), Condvar::new()));

        let t_enabled = enabled.clone();
        let t_stop = stop.clone();
        let t_peak = peak_bits.clone();
        let t_wake = wake.clone();
        thread::spawn(move || worker_loop(t_enabled, t_stop, t_peak, t_wake));

        Self {
            enabled,
            stop,
            peak_bits,
            wake,
        }
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
        if !on {
            self.peak_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
        }
        let (lock, cv) = &*self.wake;
        if let Ok(_g) = lock.lock() {
            cv.notify_all();
        }
    }

    pub fn peak(&self) -> f32 {
        if !self.enabled.load(Ordering::Relaxed) {
            return 0.0;
        }
        f32::from_bits(self.peak_bits.load(Ordering::Relaxed)).clamp(0.0, 1.0)
    }
}

impl Drop for AudioMeter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.enabled.store(false, Ordering::Relaxed);
        let (lock, cv) = &*self.wake;
        if let Ok(_g) = lock.lock() {
            cv.notify_all();
        }
    }
}

fn acquire_meter() -> Option<IAudioMeterInformation> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        device.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None).ok()
    }
}

fn worker_loop(
    enabled: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    peak_bits: Arc<AtomicU32>,
    wake: Arc<(Mutex<()>, Condvar)>,
) {
    unsafe {
        if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
            return;
        }
    }

    let mut meter: Option<IAudioMeterInformation> = None;
    let mut ticks_since_refresh: u32 = 0;

    while !stop.load(Ordering::Relaxed) {
        if !enabled.load(Ordering::Relaxed) {
            meter = None;
            peak_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
            let (lock, cv) = &*wake;
            if let Ok(mut guard) = lock.lock() {
                while !enabled.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
                    guard = match cv.wait(guard) {
                        Ok(g) => g,
                        Err(_) => break,
                    };
                }
            }
            continue;
        }

        // Refresh default endpoint periodically (~5s) so switching speakers/headphones is picked up cleanly.
        if meter.is_none() || ticks_since_refresh >= 100 {
            meter = acquire_meter();
            ticks_since_refresh = 0;
        }

        if let Some(m) = &meter {
            match unsafe { m.GetPeakValue() } {
                Ok(v) if v.is_finite() => {
                    peak_bits.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
                }
                _ => {
                    meter = None;
                    peak_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
                    thread::sleep(Duration::from_millis(450));
                    continue;
                }
            }
            ticks_since_refresh = ticks_since_refresh.saturating_add(1);
            thread::sleep(Duration::from_millis(50));
        } else {
            peak_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
            thread::sleep(Duration::from_millis(1000));
        }
    }

    drop(meter);
    unsafe {
        CoUninitialize();
    }
}
