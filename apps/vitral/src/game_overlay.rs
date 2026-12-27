//! Faixa de jogos: janela passiva, com contadores coletados fora da interface.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use vitral_system::fps::{FpsError, FpsMeter};
use vitral_system::gpu::{GpuMeter, GpuTemp};
use vitral_system::stats::CpuMeter;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{HSTRING, PCWSTR, w};

pub const CLASS_NAME: PCWSTR = w!("VitralNTFaixaJogos");

#[derive(Clone, Copy, PartialEq)]
enum Fps {
    Loading,
    Permission,
    Unavailable,
    Value(u32),
}

#[derive(Clone, Copy, PartialEq)]
struct Sample {
    fps: Fps,
    cpu: Option<u32>,
    gpu: Option<u32>,
    /// Temperatura da placa de vídeo (°C).
    gpu_temp: Option<u32>,
    ram: Option<u32>,
}

impl Sample {
    const LOADING: Self = Self { fps: Fps::Loading, cpu: None, gpu: None, gpu_temp: None, ram: None };

    fn label(self) -> String {
        let fps = match self.fps {
            Fps::Loading => "FPS …".into(),
            Fps::Permission => "FPS sem permissão".into(),
            Fps::Unavailable => "FPS —".into(),
            Fps::Value(n) => format!("FPS {n}"),
        };
        let percent = |n: Option<u32>| n.map_or_else(|| "—".into(), |v| format!("{v}%"));
        let temp = self.gpu_temp.map(|t| format!(" {t}°C")).unwrap_or_default();
        format!("{fps}  ·  CPU {}  ·  GPU {}{temp}  ·  RAM {}", percent(self.cpu), percent(self.gpu), percent(self.ram))
    }
}

struct Reader {
    target: Arc<AtomicU32>,
    samples: Receiver<(u32, Sample)>,
    stop: Option<Sender<()>>,
    thread: JoinHandle<()>,
}

impl Reader {
    fn start(pid: u32) -> std::io::Result<Self> {
        let target = Arc::new(AtomicU32::new(pid));
        let (stop, stopping) = mpsc::channel();
        let (output, samples) = mpsc::sync_channel(2);
        let requested = target.clone();
        let thread = thread::Builder::new().name("faixa-de-jogos".into()).spawn(move || {
            let (mut fps, status) = match FpsMeter::start() {
                Ok(meter) => (Some(meter), Fps::Loading),
                Err(error) => {
                    log::info!("faixa de jogos: FPS indisponível ({error:?})");
                    let status = match error {
                        FpsError::NeedPermission => Fps::Permission,
                        _ => Fps::Unavailable,
                    };
                    (None, status)
                }
            };
            let mut gpu = GpuMeter::new();
            let temp = GpuTemp::new();
            let mut cpu = CpuMeter::default();
            cpu.sample();
            let mut previous = requested.load(Ordering::Relaxed);
            while stopping.recv_timeout(Duration::from_secs(1)) == Err(RecvTimeoutError::Timeout) {
                let pid = requested.load(Ordering::Relaxed);
                let fps = fps.as_mut().map_or(status, |meter| match meter.sample(pid) {
                    Some(value) if pid == previous => Fps::Value(value.round() as u32),
                    _ => Fps::Unavailable,
                });
                previous = pid;
                let sample = Sample {
                    fps,
                    cpu: cpu.sample().map(|n| n.round() as u32),
                    gpu: gpu.as_mut().and_then(GpuMeter::sample).map(|n| n.round() as u32),
                    gpu_temp: temp.as_ref().and_then(GpuTemp::sample).map(|t| t.round() as u32),
                    ram: vitral_system::stats::memory_percent(),
                };
                let _ = output.try_send((pid, sample));
            }
        })?;
        Ok(Self { target, samples, stop: Some(stop), thread })
    }

    fn request_stop(&mut self) {
        self.stop.take();
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.request_stop();
    }
}

pub struct GameOverlay {
    hwnd: HWND,
    reader: Option<Reader>,
    display: Sample,
    rect: RECT,
}

impl Default for GameOverlay {
    fn default() -> Self {
        Self { hwnd: HWND::default(), reader: None, display: Sample::LOADING, rect: RECT::default() }
    }
}

impl GameOverlay {
    /// `area`: onde ancorar a faixa (canto superior direito). `None` = o monitor inteiro
    /// (jogo em tela cheia); `Some` = a área útil de um jogo em janela.
    pub fn update(&mut self, target: Option<(HWND, HMONITOR, Option<RECT>)>, prints: bool) {
        let Some((foreground, monitor, area)) = target else {
            self.hide();
            return;
        };
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(foreground, Some(&mut pid)); }
        if pid == 0 || pid == std::process::id() {
            self.hide();
            return;
        }
        if self.reader.as_ref().is_some_and(|r| r.thread.is_finished()) {
            self.reader = None;
        }
        if self.reader.is_none() {
            match Reader::start(pid) {
                Ok(reader) => self.reader = Some(reader),
                Err(error) => {
                    log::warn!("faixa de jogos: {error}");
                    return;
                }
            }
        }
        let Some(reader) = &self.reader else { return };
        if reader.stop.is_some() && reader.target.swap(pid, Ordering::Relaxed) != pid {
            self.show_sample(Sample::LOADING);
        }

        let scale = crate::sys::monitor_scale(monitor);
        let bounds = match area {
            // Jogo em janela: abaixo da faixa de título desenhada pelo próprio jogo, se houver.
            Some(mut r) => {
                r.top += (36.0 * scale).round() as i32;
                r
            }
            None => crate::sys::monitor_info(monitor).rcMonitor,
        };
        let pad = (12.0 * scale).round() as i32;
        let width = ((440.0 * scale).round() as i32).min(bounds.right - bounds.left - 2 * pad);
        let height = (34.0 * scale).round() as i32;
        if width <= 0 || bounds.bottom - bounds.top < height + pad {
            self.hide();
            return;
        }
        let rect = RECT { left: bounds.right - pad - width, top: bounds.top + pad, right: bounds.right - pad, bottom: bounds.top + pad + height };
        unsafe {
            if self.hwnd.is_invalid() {
                let Ok(hwnd) = CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT,
                    CLASS_NAME, &HSTRING::from(Sample::LOADING.label()), WS_POPUP,
                    rect.left, rect.top, width, height, None, None,
                    GetModuleHandleW(None).ok().map(Into::into), None,
                ) else {
                    self.hide();
                    return;
                };
                self.hwnd = hwnd;
                self.display = Sample::LOADING;
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 246, LWA_ALPHA);
                if !prints {
                    let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
                }
                self.rect = RECT::default();
            }
            if self.rect != rect {
                let round = (14.0 * scale).round() as i32;
                let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, round, round);
                if !region.is_invalid() && SetWindowRgn(self.hwnd, Some(region), true) == 0 {
                    let _ = DeleteObject(region.into());
                }
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), rect.left, rect.top, width, height, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                self.rect = rect;
            } else {
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE);
            }
        }
        if let Some(reader) = self.reader.as_ref().filter(|reader| reader.stop.is_some()) {
            let next = reader.samples.try_iter().filter_map(|(target, sample)| (target == pid).then_some(sample)).last();
            if let Some(sample) = next {
                self.show_sample(sample);
            }
        }
    }

    fn show_sample(&mut self, sample: Sample) {
        if self.display != sample && !self.hwnd.is_invalid() {
            self.display = sample;
            unsafe {
                let _ = SetWindowTextW(self.hwnd, &HSTRING::from(sample.label()));
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    pub fn hide(&mut self) {
        if let Some(reader) = &mut self.reader {
            reader.request_stop();
        }
        if self.reader.as_ref().is_some_and(|r| r.thread.is_finished()) {
            self.reader = None;
        }
        let hwnd = std::mem::take(&mut self.hwnd);
        if !hwnd.is_invalid() {
            unsafe { let _ = DestroyWindow(hwnd); }
        }
    }

    pub fn shutdown(&mut self) {
        self.hide();
        if let Some(reader) = &self.reader {
            // Dá tempo ao ETW para liberar a sessão sem prender a saída se o driver travar.
            let end = std::time::Instant::now() + Duration::from_secs(2);
            while !reader.thread.is_finished() && std::time::Instant::now() < end {
                thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

pub unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => unsafe {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut paint);
            let mut rect = RECT::default();
            let _ = GetClientRect(hwnd, &mut rect);
            let background = CreateSolidBrush(COLORREF(0x0022_1814));
            FillRect(dc, &rect, background);
            let _ = DeleteObject(background.into());
            let dpi = GetDpiForWindow(hwnd).max(96) as i32;
            let font = CreateFontW(
                -15 * dpi / 96, 0, 0, 0, FW_SEMIBOLD.0 as i32, 0, 0, 0, DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY, 0, w!("Segoe UI"),
            );
            let old = (!font.is_invalid()).then(|| SelectObject(dc, font.into()));
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(0x00FC_F6EE));
            let mut text = [0u16; 100];
            let n = GetWindowTextW(hwnd, &mut text).max(0) as usize;
            DrawTextW(dc, &mut text[..n], &mut rect, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            if let Some(old) = old {
                SelectObject(dc, old);
                let _ = DeleteObject(font.into());
            }
            let _ = EndPaint(hwnd, &paint);
            LRESULT(0)
        },
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
