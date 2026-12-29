//! Windows 硬件选区录屏实现：优先 `Windows.Graphics.Capture` (WGC) + Direct3D11 仅裁剪区回读，
//! 不支持或初始化失败时优雅自动降级至 GDI `BitBlt` 定时抓帧。
#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use orava_core::PlatformError;
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HWND, RECT, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Resource, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, GetMonitorInfoW, HGDIOBJ, HMONITOR,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::Win32::UI::WindowsAndMessaging::{
    CURSOR_SHOWING, CURSORINFO, DI_NORMAL, DrawIconEx, GetCursorInfo, GetIconInfo, ICONINFO,
    SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
};
use windows::core::{IInspectable, Interface, factory};

use crate::capture_placement::DpiScope;
use crate::recording::{
    DEFAULT_GIF_QUALITY, FrameEncoder, FramePacer, GifskiEncoder, MAX_RECORD_DURATION_SECS,
    RecordConfig, RecordOutput, RecordSnapshot, RecordingClock, clamp_region_to_monitor,
    compute_scaled_dimensions, crop_bgra_to_rgba_scaled, estimate_gif_bytes,
};
use crate::screenshot::ScreenRect;

pub(crate) fn rename_new(tmp: &std::path::Path, output: &std::path::Path) -> std::io::Result<()> {
    let from = windows::core::HSTRING::from(tmp.as_os_str());
    let to = windows::core::HSTRING::from(output.as_os_str());
    // SAFETY: 两个同目录路径均由独立的 NUL 结尾 UTF-16 缓冲区持有，调用期间有效，不替换已有文件。
    unsafe { windows::Win32::Storage::FileSystem::MoveFileW(&from, &to) }
        .map_err(std::io::Error::from)
}

const TICK_INTERVAL: Duration = Duration::from_millis(120);

/// HTTRANSPARENT 只能继续查找同线程窗口。物理选区必须从边框 HWND 的命中区域挖空，
/// 才能让其他进程直接收到输入。这只用于直角录屏框，不裁切 GPUI 圆角或阴影。
pub fn hollow_recording_frame(hwnd: isize, width: u32, height: u32, border: i32) -> bool {
    use windows::Win32::Graphics::Gdi::{
        CombineRgn, CreateRectRgn, RGN_DIFF, RGN_ERROR, SetWindowRgn,
    };
    let (Ok(w), Ok(h)) = (i32::try_from(width), i32::try_from(height)) else {
        return false;
    };
    if hwnd == 0 || border <= 0 || border >= w - border || border >= h - border {
        return false;
    }
    // SAFETY: 调用方传入自有窗口。两个矩形均使用窗口相对物理坐标，内区始终销毁；
    // 仅在系统成功接管外区时放弃所有权，否则销毁已创建的外区。
    unsafe {
        let outer = CreateRectRgn(0, 0, w, h);
        if outer.0.is_null() {
            return false;
        }
        let inner = CreateRectRgn(border, border, w - border, h - border);
        let ok = !inner.0.is_null()
            && CombineRgn(Some(outer), Some(outer), Some(inner), RGN_DIFF) != RGN_ERROR
            && SetWindowRgn(HWND(hwnd as *mut _), Some(outer), false) != 0;
        if !inner.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(inner.0));
        }
        if !ok {
            let _ = DeleteObject(HGDIOBJ(outer.0));
        }
        ok
    }
}

/// 设置窗口对屏幕捕获隐身（`WDA_EXCLUDEFROMCAPTURE`）或恢复正常可见（`WDA_NONE`）。
pub fn set_window_exclude_from_capture(hwnd: isize, exclude: bool) -> bool {
    if hwnd == 0 {
        return false;
    }
    let affinity = if exclude {
        WDA_EXCLUDEFROMCAPTURE
    } else {
        WDA_NONE
    };
    // SAFETY: 仅传入由调用方提供的本进程自有 HWND 标量与标准 Win32 亲和性常量，不读写外部缓冲区。
    unsafe { SetWindowDisplayAffinity(HWND(hwnd as *mut core::ffi::c_void), affinity) }.is_ok()
}

/// WinRT 线程作用域守卫：仅在本线程成功调用 `RoInitialize` 时于作用域结束调用 `RoUninitialize`。
struct WinRtScope {
    should_uninit: bool,
}

impl WinRtScope {
    fn enter() -> Result<Self, windows::core::Error> {
        // SAFETY: 在专用抓帧后台线程初始化多线程套间 WinRT；若线程已按其他套间初始化则保留现状不反初始化。
        match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            Ok(()) => Ok(Self {
                should_uninit: true,
            }),
            Err(err) if err.code() == RPC_E_CHANGED_MODE => Ok(Self {
                should_uninit: false,
            }),
            Err(err) => Err(err),
        }
    }
}

impl Drop for WinRtScope {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: 与同一线程此前成功的 `RoInitialize` 成对配平，此时全部 COM/WinRT 对象均已先于守卫释放。
            unsafe {
                RoUninitialize();
            }
        }
    }
}

struct SharedState {
    clock: Mutex<RecordingClock>,
    paused: AtomicBool,
    pause_epoch: AtomicU32,
    stop_requested: AtomicBool,
    cancel_requested: Arc<AtomicBool>,
    max_duration: Duration,
    frames: AtomicU32,
    written_bytes: AtomicU64,
    out_width: u32,
    out_height: u32,
    wake_lock: Mutex<bool>,
    wake_cv: Condvar,
}

impl SharedState {
    fn notify(&self) {
        let mut ready = self
            .wake_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *ready = true;
        self.wake_cv.notify_all();
    }

    fn wait_timeout(&self, timeout: Duration) {
        let mut ready = self
            .wake_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *ready {
            *ready = false;
            return;
        }
        let (mut guard, _) = self
            .wake_cv
            .wait_timeout(ready, timeout)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = false;
    }

    fn snapshot(&self) -> RecordSnapshot {
        let now = Instant::now();
        let elapsed_ms = {
            let clock = self
                .clock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            clock
                .active_elapsed_ms(now)
                .min(self.max_duration.as_millis() as u64)
        };
        let frames = self.frames.load(Ordering::Acquire);
        let written = self.written_bytes.load(Ordering::Acquire);
        RecordSnapshot {
            elapsed_ms,
            frames,
            paused: self.paused.load(Ordering::Acquire),
            estimated_bytes: estimate_gif_bytes(written, frames, self.out_width, self.out_height),
            encoding_progress: None,
        }
    }
}

enum CaptureExit {
    ReadyToEncode(Box<dyn FrameEncoder>, Duration),
    Cancelled,
    Failed(PlatformError),
}

pub(crate) struct WindowsRecordingSession {
    shared: Arc<SharedState>,
    worker: Option<JoinHandle<CaptureExit>>,
    finished: bool,
}

impl WindowsRecordingSession {
    pub(crate) fn start(
        config: RecordConfig,
        cancelled: Arc<AtomicBool>,
        on_tick: Box<dyn Fn(RecordSnapshot) + Send + 'static>,
        on_auto_stop: Box<dyn FnOnce() + Send + 'static>,
    ) -> Result<Self, PlatformError> {
        let r = config.region;
        if r.width == 0
            || r.height == 0
            || r.width > 8192
            || r.height > 8192
            || r.width * r.height > crate::screenshot::PIXELS_MAX
            || r.x.checked_add_unsigned(r.width).is_none()
            || r.y.checked_add_unsigned(r.height).is_none()
        {
            return Err(PlatformError::ReadFailed(
                "invalid or oversized recording region".to_owned(),
            ));
        }

        let (out_width, out_height) =
            compute_scaled_dimensions(config.region.width, config.region.height, config.scale);

        let encoder: Box<dyn FrameEncoder> = Box::new(GifskiEncoder::with_cancel(
            config.output_path.clone(),
            out_width,
            out_height,
            DEFAULT_GIF_QUALITY,
            cancelled.clone(),
        )?);

        let shared = Arc::new(SharedState {
            clock: Mutex::new(RecordingClock::new(Instant::now())),
            paused: AtomicBool::new(false),
            pause_epoch: AtomicU32::new(0),
            stop_requested: AtomicBool::new(false),
            cancel_requested: cancelled,
            max_duration: Duration::from_secs(u64::from(
                config.max_duration_secs.clamp(1, MAX_RECORD_DURATION_SECS),
            )),
            frames: AtomicU32::new(0),
            written_bytes: AtomicU64::new(0),
            out_width,
            out_height,
            wake_lock: Mutex::new(false),
            wake_cv: Condvar::new(),
        });

        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), PlatformError>>();
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("orava-win-recorder".to_owned())
            .spawn(move || {
                capture_thread_main(
                    config,
                    out_width,
                    out_height,
                    encoder,
                    worker_shared,
                    on_tick,
                    on_auto_stop,
                    ready_tx,
                )
            })
            .map_err(|err| {
                PlatformError::WatchFailed(format!("failed to spawn recording thread: {err}"))
            })?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                shared,
                worker: Some(worker),
                finished: false,
            }),
            Ok(Err(err)) => {
                let _ = worker.join();
                Err(err)
            }
            Err(_) => {
                let _ = worker.join();
                Err(PlatformError::WatchFailed(
                    "recording thread exited before initialization completed".to_owned(),
                ))
            }
        }
    }

    pub(crate) fn pause(&self) {
        let mut clock = self
            .shared
            .clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        clock.pause(Instant::now());
        self.shared.paused.store(true, Ordering::Release);
        self.shared.pause_epoch.fetch_add(1, Ordering::Release);
        self.shared.notify();
    }

    pub(crate) fn resume(&self) {
        let mut clock = self
            .shared
            .clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        clock.resume(Instant::now());
        self.shared.paused.store(false, Ordering::Release);
        self.shared.notify();
    }

    pub(crate) fn is_paused(&self) -> bool {
        self.shared.paused.load(Ordering::Acquire)
    }

    pub(crate) fn snapshot(&self) -> RecordSnapshot {
        self.shared.snapshot()
    }

    pub(crate) fn stop_and_encode(
        mut self,
        on_progress: &mut dyn FnMut(f32),
    ) -> Result<RecordOutput, PlatformError> {
        self.finished = true;
        // 在点击停止时截断计时，不能把 GPU 回读、编码背压或 COM 释放耗时计入 GIF。
        self.shared
            .clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pause(Instant::now());
        self.shared.stop_requested.store(true, Ordering::Release);
        self.shared.notify();

        let exit = self
            .worker
            .take()
            .ok_or_else(|| PlatformError::WriteFailed("recording thread already stopped".into()))?
            .join()
            .map_err(|_| PlatformError::WriteFailed("recording thread panicked".into()))?;

        match exit {
            CaptureExit::ReadyToEncode(encoder, duration) => {
                let mut output = encoder.finish(on_progress)?;
                output.duration_ms = (duration.as_millis() as u64).max(20);
                Ok(output)
            }
            CaptureExit::Cancelled => Err(PlatformError::WriteFailed(
                "recording was cancelled".to_owned(),
            )),
            CaptureExit::Failed(err) => Err(err),
        }
    }

    pub(crate) fn cancel(mut self) {
        self.finished = true;
        self.cancel_inner();
    }

    fn cancel_inner(&mut self) {
        self.shared.cancel_requested.store(true, Ordering::Release);
        self.shared.stop_requested.store(true, Ordering::Release);
        self.shared.notify();
        if let Some(worker) = self.worker.take()
            && let Ok(CaptureExit::ReadyToEncode(encoder, _)) = worker.join()
        {
            encoder.cancel();
        }
    }
}

impl Drop for WindowsRecordingSession {
    fn drop(&mut self) {
        if !self.finished {
            self.cancel_inner();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn capture_thread_main(
    config: RecordConfig,
    out_width: u32,
    out_height: u32,
    mut encoder: Box<dyn FrameEncoder>,
    shared: Arc<SharedState>,
    on_tick: Box<dyn Fn(RecordSnapshot) + Send + 'static>,
    on_auto_stop: Box<dyn FnOnce() + Send + 'static>,
    ready_tx: mpsc::Sender<Result<(), PlatformError>>,
) -> CaptureExit {
    let Ok(_dpi) = DpiScope::physical() else {
        let _ = ready_tx.send(Err(PlatformError::ReadFailed(
            "physical DPI context unavailable".into(),
        )));
        return CaptureExit::Cancelled;
    };
    let winrt = WinRtScope::enter();
    let mut wgc = winrt
        .as_ref()
        .map_err(ToString::to_string)
        .and_then(|_| WgcPipeline::try_new(&config, shared.clone()))
        .map_err(|err| tracing::warn!(%err,"WGC unavailable, using GDI"))
        .ok();
    let mut gdi = None;
    let mut pacer = FramePacer::new(config.fps);
    let mut last_tick = Instant::now();
    let mut last_frame = None;
    let mut last_pts = Duration::ZERO;
    let mut auto_stop = Some(on_auto_stop);
    let mut pause_epoch = 0;
    let _ = ready_tx.send(Ok(()));

    // 两种后端共用一套节流、暂停、超时及失败出口。先节流再取最新帧，避免高刷屏逐帧回读。
    let result = (|| -> Result<(), PlatformError> {
        loop {
            if shared.cancel_requested.load(Ordering::Acquire)
                || shared.stop_requested.load(Ordering::Acquire)
            {
                break;
            }
            let (paused, elapsed, epoch) = {
                let clock = shared
                    .clock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                (
                    clock.is_paused(),
                    clock.active_elapsed(Instant::now()),
                    shared.pause_epoch.load(Ordering::Acquire),
                )
            };
            if elapsed >= shared.max_duration {
                if let Some(cb) = auto_stop.take() {
                    cb()
                }
                break;
            }
            // 即使暂停和恢复都发生在一次慢回读内，也必须丢弃暂停之前的帧池。
            if epoch != pause_epoch {
                wgc.take();
                if paused {
                    shared.wait_timeout(Duration::from_secs(60));
                    continue;
                }
                pause_epoch = epoch;
                if gdi.is_none() && winrt.is_ok() {
                    wgc = WgcPipeline::try_new(&config, shared.clone())
                        .map_err(|err| tracing::warn!(%err, "WGC resume failed, using GDI"))
                        .ok();
                }
            }
            if last_tick.elapsed() >= TICK_INTERVAL {
                last_tick = Instant::now();
                on_tick(shared.snapshot());
            }
            let remaining = pacer.remaining(elapsed);
            if !remaining.is_zero() {
                shared.wait_timeout(remaining.min(shared.max_duration - elapsed));
                continue;
            }
            let mut next = None;
            if let Some(pipeline) = wgc.as_mut() {
                match pipeline.try_read_latest_frame(config.region, out_width, out_height) {
                    Ok(Some(frame)) => next = Some(frame),
                    Ok(None)
                        if pipeline.received_frame
                            || pipeline.started.elapsed() < Duration::from_secs(1) =>
                    {
                        shared.wait_timeout(TICK_INTERVAL.min(shared.max_duration - elapsed));
                        continue;
                    }
                    Ok(None) => tracing::warn!("WGC first frame timed out, using GDI"),
                    Err(err) => tracing::warn!(%err,"WGC frame read failed, using GDI"),
                }
            }
            let rgba = if let Some(frame) = next {
                frame
            } else {
                wgc.take();
                let grabber = match &mut gdi {
                    Some(existing) => existing,
                    None => gdi.insert(GdiGrabber::new(config.region)?),
                };
                grabber.grab_rgba(config.capture_cursor, out_width, out_height)?
            };
            if shared.cancel_requested.load(Ordering::Acquire)
                || shared.paused.load(Ordering::Acquire)
                || shared.pause_epoch.load(Ordering::Acquire) != epoch
            {
                continue;
            }
            if !pacer.should_accept(elapsed) {
                continue;
            }
            last_pts = if last_frame.is_none() {
                Duration::ZERO
            } else {
                elapsed
            };
            last_frame = Some(rgba.clone());
            encoder.push_frame(rgba, last_pts.as_secs_f64())?;
            shared.frames.fetch_add(1, Ordering::AcqRel);
            shared
                .written_bytes
                .store(encoder.written_bytes(), Ordering::Release);
        }
        Ok(())
    })();
    let duration = shared
        .clock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .active_elapsed(Instant::now())
        .min(shared.max_duration);
    drop(wgc);
    drop(gdi);
    drop(winrt);
    if shared.cancel_requested.load(Ordering::Acquire) {
        encoder.cancel();
        return CaptureExit::Cancelled;
    }
    let result = result.and_then(|()| {
        let frame = last_frame
            .ok_or_else(|| PlatformError::ReadFailed("no recording frame received".into()))?;
        finish_timeline(encoder.as_mut(), frame, last_pts, duration)
    });
    if let Err(err) = result {
        // 主动通知拥有者回收失败的线程，不能让控制条等到用户再次点击停止。
        if let Some(cb) = auto_stop.take() {
            cb()
        }
        encoder.cancel();
        return CaptureExit::Failed(err);
    }
    CaptureExit::ReadyToEncode(encoder, duration)
}

fn finish_timeline(
    encoder: &mut dyn FrameEncoder,
    frame: Vec<u8>,
    last: Duration,
    end: Duration,
) -> Result<(), PlatformError> {
    // gifski 用最后两个 PTS 的差作为末帧延时，并合并相同帧。把重复帧放在剩余时间的中点。
    let tail = end.saturating_sub(last);
    encoder.push_frame(frame, (last + tail / 2).as_secs_f64())
}

fn find_monitor_for_region(region: ScreenRect) -> Result<(HMONITOR, ScreenRect), PlatformError> {
    let right = region.x.saturating_add_unsigned(region.width);
    let bottom = region.y.saturating_add_unsigned(region.height);
    let rect = RECT {
        left: region.x,
        top: region.y,
        right,
        bottom,
    };
    // SAFETY: MonitorFromRect 接收只读栈上 RECT 指针；GetMonitorInfoW 接收已填写 cbSize 的栈上 MONITORINFO。
    unsafe {
        let monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST);
        if monitor.0.is_null() {
            return Err(PlatformError::ReadFailed(
                "failed to resolve monitor for recording region".to_owned(),
            ));
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return Err(PlatformError::ReadFailed(
                "GetMonitorInfoW failed for recording monitor".to_owned(),
            ));
        }
        let r = info.rcMonitor;
        let mon_rect = ScreenRect::from_edges(r.left, r.top, r.right, r.bottom)
            .map_err(|_| PlatformError::ReadFailed("invalid monitor bounds".to_owned()))?;
        Ok((monitor, mon_rect))
    }
}

struct WgcPipeline {
    monitor_rect: ScreenRect,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    frame_pool: Direct3D11CaptureFramePool,
    session: Option<GraphicsCaptureSession>,
    token: Option<i64>,
    started: Instant,
    received_frame: bool,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
}

impl WgcPipeline {
    fn try_new(config: &RecordConfig, shared: Arc<SharedState>) -> Result<Self, String> {
        let supported = GraphicsCaptureSession::IsSupported().map_err(|e| e.to_string())?;
        if !supported {
            return Err("Windows.Graphics.Capture is not supported on this OS".to_owned());
        }

        let (monitor, monitor_rect) =
            find_monitor_for_region(config.region).map_err(|e| e.to_string())?;

        let crop = clamp_region_to_monitor(
            config.region,
            monitor_rect,
            monitor_rect.width,
            monitor_rect.height,
        );
        if !matches!(crop,Some((_,_,w,h)) if (w,h)==(config.region.width,config.region.height)) {
            return Err("selection spans monitors".into());
        }
        let (device, context) = create_d3d11_device().map_err(|e| e.to_string())?;
        let dxgi_device: IDXGIDevice = device.cast().map_err(|e| e.to_string())?;

        // SAFETY: dxgi_device 是刚创建的有效 D3D11 设备对应的 DXGI 接口。
        let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }
            .map_err(|e| e.to_string())?;
        let winrt_device: IDirect3DDevice = inspectable.cast().map_err(|e| e.to_string())?;

        let interop: IGraphicsCaptureItemInterop =
            factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                .map_err(|e| e.to_string())?;
        // SAFETY: monitor 为当前有效 HMONITOR，请求创建标准 WinRT GraphicsCaptureItem。
        let item: GraphicsCaptureItem =
            unsafe { interop.CreateForMonitor(monitor) }.map_err(|e| e.to_string())?;
        let item_size = item.Size().map_err(|e| e.to_string())?;
        if item_size.Width <= 0 || item_size.Height <= 0 {
            return Err("WGC capture item returned empty dimensions".to_owned());
        }

        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            item_size,
        )
        .map_err(|e| e.to_string())?;

        // 从创建帧池起就持有析构守卫，后续任意一步失败也能撤销令牌、关闭会话及帧池。
        let mut pipeline = Self {
            monitor_rect,
            device,
            context,
            frame_pool,
            session: None,
            token: None,
            staging: None,
            started: Instant::now(),
            received_frame: false,
        };
        let handler =
            TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |_, _| {
                shared.notify();
                Ok(())
            });
        pipeline.token = Some(
            pipeline
                .frame_pool
                .FrameArrived(&handler)
                .map_err(|e| e.to_string())?,
        );
        let session = pipeline.session.insert(
            pipeline
                .frame_pool
                .CreateCaptureSession(&item)
                .map_err(|e| e.to_string())?,
        );
        if let Err(error) = session.SetIsCursorCaptureEnabled(config.capture_cursor)
            && !config.capture_cursor
        {
            return Err(error.to_string());
        }
        let _ = session.SetIsBorderRequired(false);
        session.StartCapture().map_err(|e| e.to_string())?;
        pipeline.started = Instant::now();
        Ok(pipeline)
    }

    fn ensure_staging(
        &mut self,
        width: u32,
        height: u32,
    ) -> Result<ID3D11Texture2D, PlatformError> {
        if let Some((ref tex, w, h)) = self.staging
            && w == width
            && h == height
        {
            return Ok(tex.clone());
        }

        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut tex_out = None;
        // SAFETY: self.device 为有效 D3D11 设备，desc 为已完整初始化的只读结构体，tex_out 为合法栈上输出槽。
        unsafe {
            self.device
                .CreateTexture2D(&desc, None, Some(&mut tex_out))
                .map_err(|e| PlatformError::ReadFailed(format!("CreateTexture2D failed: {e}")))?;
        }
        let tex = tex_out.ok_or_else(|| {
            PlatformError::ReadFailed("CreateTexture2D returned null texture".to_owned())
        })?;
        self.staging = Some((tex.clone(), width, height));
        Ok(tex)
    }

    fn try_read_latest_frame(
        &mut self,
        region: ScreenRect,
        out_width: u32,
        out_height: u32,
    ) -> Result<Option<Vec<u8>>, PlatformError> {
        // 丢弃积压旧帧，仅保留最新到达的一帧以降低延迟并避免拷贝浪费。
        let mut latest = None;
        for _ in 0..2 {
            let Ok(frame) = self.frame_pool.TryGetNextFrame() else {
                break;
            };
            if let Some(prev) = latest.replace(frame) {
                let _ = prev.Close();
            }
        }
        let Some(frame) = latest else {
            return Ok(None);
        };

        self.received_frame = true;
        let result = (|| -> Result<Option<Vec<u8>>, PlatformError> {
            let size = frame
                .ContentSize()
                .map_err(|e| PlatformError::ReadFailed(e.to_string()))?;
            let surface = frame
                .Surface()
                .map_err(|e| PlatformError::ReadFailed(format!("frame.Surface failed: {e}")))?;
            let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(|e| {
                PlatformError::ReadFailed(format!("IDirect3DDxgiInterfaceAccess cast failed: {e}"))
            })?;
            // SAFETY: surface 为当前帧有效的 Direct3D11 表面，请求其底层 ID3D11Texture2D 接口。
            let src_tex: ID3D11Texture2D = unsafe { access.GetInterface() }
                .map_err(|e| PlatformError::ReadFailed(format!("GetInterface failed: {e}")))?;

            let mut desc = D3D11_TEXTURE2D_DESC::default();
            // SAFETY: src_tex 为有效 COM 对象，desc 为可写栈上输出结构体。
            unsafe {
                src_tex.GetDesc(&mut desc);
            }
            let Some((crop_x, crop_y, crop_w, crop_h)) = clamp_region_to_monitor(
                region,
                self.monitor_rect,
                desc.Width.min(size.Width.max(0) as u32),
                desc.Height.min(size.Height.max(0) as u32),
            ) else {
                return Err(PlatformError::ReadFailed(
                    "selection outside WGC texture".into(),
                ));
            };
            if (crop_w, crop_h) != (region.width, region.height) {
                return Err(PlatformError::ReadFailed("WGC texture size changed".into()));
            }

            let staging = self.ensure_staging(crop_w, crop_h)?;
            let src_res: ID3D11Resource = src_tex
                .cast()
                .map_err(|e| PlatformError::ReadFailed(format!("src resource cast: {e}")))?;
            let dst_res: ID3D11Resource = staging
                .cast()
                .map_err(|e| PlatformError::ReadFailed(format!("dst resource cast: {e}")))?;

            let src_box = D3D11_BOX {
                left: crop_x,
                top: crop_y,
                front: 0,
                right: crop_x + crop_w,
                bottom: crop_y + crop_h,
                back: 1,
            };

            // SAFETY: src_box 已按 desc.Width/Height 严格钳位且 staging 尺寸精确等于 crop_w x crop_h；
            // Map/Unmap 成对配平，切片长度严格受 RowPitch * crop_h 约束。
            unsafe {
                self.context.CopySubresourceRegion(
                    &dst_res,
                    0,
                    0,
                    0,
                    0,
                    &src_res,
                    0,
                    Some(&src_box),
                );
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.context
                    .Map(&dst_res, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .map_err(|e| PlatformError::ReadFailed(format!("D3D11 Map failed: {e}")))?;

                let rgba_res = if mapped.pData.is_null() || mapped.RowPitch < crop_w * 4 {
                    Err(PlatformError::ReadFailed(
                        "D3D11 Map returned invalid rows".to_owned(),
                    ))
                } else {
                    let stride = mapped.RowPitch as usize;
                    // 末行不读取行尾对齐填充；D3D11 的 2D 纹理宽高与行距在当前 x64 目标可寻址范围内。
                    let total_len = stride * (crop_h as usize - 1) + crop_w as usize * 4;
                    let bytes = std::slice::from_raw_parts(mapped.pData.cast::<u8>(), total_len);
                    crop_bgra_to_rgba_scaled(
                        bytes, stride, crop_w, crop_h, 0, 0, crop_w, crop_h, out_width, out_height,
                    )
                };
                self.context.Unmap(&dst_res, 0);
                rgba_res.map(Some)
            }
        })();

        let _ = frame.Close();
        result
    }
}

impl Drop for WgcPipeline {
    fn drop(&mut self) {
        if let Some(token) = self.token.take()
            && let Err(err) = self.frame_pool.RemoveFrameArrived(token)
        {
            tracing::warn!(%err,"WGC revoke failed");
        }
        if let Some(session) = self.session.take()
            && let Err(err) = session.Close()
        {
            tracing::warn!(%err,"WGC session close failed");
        }
        if let Err(err) = self.frame_pool.Close() {
            tracing::warn!(%err,"WGC pool close failed");
        }
    }
}

fn create_d3d11_device() -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let feature_levels = [
        D3D_FEATURE_LEVEL_11_1,
        D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_10_0,
    ];
    for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let mut device = None;
        let mut context = None;
        // SAFETY: 仅传入标准 D3D11 常量与本线程栈上输出指针。
        let res = unsafe {
            D3D11CreateDevice(
                None,
                driver,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        if res.is_ok()
            && let (Some(d), Some(c)) = (device, context)
        {
            return Ok((d, c));
        }
    }
    Err(windows::core::Error::from_thread())
}

struct GdiGrabber {
    region: ScreenRect,
    screen_dc: windows::Win32::Graphics::Gdi::HDC,
    mem_dc: windows::Win32::Graphics::Gdi::HDC,
    bitmap: HGDIOBJ,
    old_obj: HGDIOBJ,
    pixels_ptr: *const u8,
    stride: usize,
}

impl GdiGrabber {
    fn new(region: ScreenRect) -> Result<Self, PlatformError> {
        let w = i32::try_from(region.width)
            .map_err(|_| PlatformError::ReadFailed("region width overflow".to_owned()))?;
        let h = i32::try_from(region.height)
            .map_err(|_| PlatformError::ReadFailed("region height overflow".to_owned()))?;
        let stride = (region.width as usize)
            .checked_mul(4)
            .ok_or_else(|| PlatformError::ReadFailed("DIB stride overflow".to_owned()))?;

        // SAFETY: 所有 GDI 句柄均在当前线程创建、使用并在 Drop 中按相反顺序完整释放。
        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.0.is_null() {
                return Err(PlatformError::ReadFailed("GetDC(None) failed".to_owned()));
            }
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.0.is_null() {
                let _ = ReleaseDC(None, screen_dc);
                return Err(PlatformError::ReadFailed(
                    "CreateCompatibleDC failed".to_owned(),
                ));
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut pixels = std::ptr::null_mut();
            let bitmap =
                match CreateDIBSection(Some(screen_dc), &bmi, DIB_RGB_COLORS, &mut pixels, None, 0)
                {
                    Ok(bmp) => bmp,
                    Err(err) => {
                        let _ = DeleteDC(mem_dc);
                        let _ = ReleaseDC(None, screen_dc);
                        return Err(PlatformError::ReadFailed(format!(
                            "CreateDIBSection failed: {err}"
                        )));
                    }
                };
            let obj = HGDIOBJ(bitmap.0);
            let old_obj = SelectObject(mem_dc, obj);
            if pixels.is_null() || old_obj.0.is_null() || old_obj.0 as isize == -1 {
                let _ = DeleteDC(mem_dc);
                let _ = DeleteObject(obj);
                let _ = ReleaseDC(None, screen_dc);
                return Err(PlatformError::ReadFailed(
                    "SelectObject failed for GDI recording surface".to_owned(),
                ));
            }
            Ok(Self {
                region,
                screen_dc,
                mem_dc,
                bitmap: obj,
                old_obj,
                pixels_ptr: pixels.cast::<u8>(),
                stride,
            })
        }
    }

    fn grab_rgba(
        &mut self,
        capture_cursor: bool,
        out_width: u32,
        out_height: u32,
    ) -> Result<Vec<u8>, PlatformError> {
        let w = self.region.width as i32;
        let h = self.region.height as i32;
        // SAFETY: mem_dc 选入了尺寸为 region.width x region.height 的 32bpp 顶向下 DIB；
        // GdiFlush 确保全部像素已写入 DIB 后再由 Rust 只读切片读取。
        unsafe {
            BitBlt(
                self.mem_dc,
                0,
                0,
                w,
                h,
                Some(self.screen_dc),
                self.region.x,
                self.region.y,
                SRCCOPY | CAPTUREBLT,
            )
            .map_err(|e| PlatformError::ReadFailed(format!("BitBlt failed: {e}")))?;

            if capture_cursor {
                draw_cursor_onto_dc(self.mem_dc, self.region);
            }

            if !GdiFlush().as_bool() {
                return Err(PlatformError::ReadFailed("GdiFlush failed".into()));
            }
            let byte_len = self.stride * self.region.height as usize;
            let slice = std::slice::from_raw_parts(self.pixels_ptr, byte_len);
            crop_bgra_to_rgba_scaled(
                slice,
                self.stride,
                self.region.width,
                self.region.height,
                0,
                0,
                self.region.width,
                self.region.height,
                out_width,
                out_height,
            )
        }
    }
}

impl Drop for GdiGrabber {
    fn drop(&mut self) {
        // SAFETY: 与 `GdiGrabber::new` 分配的句柄一一配对释放。
        unsafe {
            let _ = SelectObject(self.mem_dc, self.old_obj);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.mem_dc);
            let _ = ReleaseDC(None, self.screen_dc);
        }
    }
}

unsafe fn draw_cursor_onto_dc(dc: windows::Win32::Graphics::Gdi::HDC, region: ScreenRect) {
    let mut ci = CURSORINFO {
        cbSize: std::mem::size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: 仅查询系统光标信息并绘制至本地内存 DC；如获取了 ICONINFO 的位图副本则立即销毁。
    unsafe {
        if GetCursorInfo(&mut ci).is_err()
            || (ci.flags.0 & CURSOR_SHOWING.0) == 0
            || ci.hCursor.0.is_null()
        {
            return;
        }
        let mut hotspot_x = 0i32;
        let mut hotspot_y = 0i32;
        let mut icon_info = ICONINFO::default();
        if GetIconInfo(
            windows::Win32::UI::WindowsAndMessaging::HICON(ci.hCursor.0),
            &mut icon_info,
        )
        .is_ok()
        {
            hotspot_x = icon_info.xHotspot as i32;
            hotspot_y = icon_info.yHotspot as i32;
            if !icon_info.hbmMask.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(icon_info.hbmMask.0));
            }
            if !icon_info.hbmColor.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(icon_info.hbmColor.0));
            }
        }
        let x = ci
            .ptScreenPos
            .x
            .saturating_sub(region.x)
            .saturating_sub(hotspot_x);
        let y = ci
            .ptScreenPos
            .y
            .saturating_sub(region.y)
            .saturating_sub(hotspot_y);
        let _ = DrawIconEx(
            dc,
            x,
            y,
            windows::Win32::UI::WindowsAndMessaging::HICON(ci.hCursor.0),
            0,
            0,
            0,
            None,
            DI_NORMAL,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_EX_NOACTIVATE, WS_POPUP,
    };
    use windows::core::w;

    #[test]
    fn set_window_exclude_from_capture_rejects_null_and_toggles_owned_hwnd()
    -> windows::core::Result<()> {
        assert!(!set_window_exclude_from_capture(0, true));
        // SAFETY: 创建测试私有隐藏窗口，仅在当前测试线程内切换亲和性并在断言前销毁。
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("Orava recording affinity test"),
                WS_POPUP,
                0,
                0,
                32,
                32,
                None,
                None,
                None,
                None,
            )
        }?;
        let raw = hwnd.0 as isize;
        assert!(hollow_recording_frame(raw, 32, 32, 3));
        assert!(!hollow_recording_frame(raw, 6, 6, 3));
        // SAFETY: 在当前线程私有窗口上复制命中区域，查询后只销毁该副本。
        let (edge, inside) = unsafe {
            use windows::Win32::Graphics::Gdi::{CreateRectRgn, GetWindowRgn, PtInRegion};
            let r = CreateRectRgn(0, 0, 0, 0);
            let _ = GetWindowRgn(hwnd, r);
            let result = (
                PtInRegion(r, 2, 16).as_bool(),
                PtInRegion(r, 3, 16).as_bool(),
            );
            let _ = DeleteObject(HGDIOBJ(r.0));
            result
        };
        assert!(edge && !inside);
        let excluded = set_window_exclude_from_capture(raw, true);
        let restored = set_window_exclude_from_capture(raw, false);
        // SAFETY: 销毁当前测试创建的私有窗口。
        unsafe { DestroyWindow(hwnd) }?;
        assert!(excluded);
        assert!(restored);
        Ok(())
    }

    #[test]
    fn recording_static_tail_matches_active_time_in_encoded_gif()
    -> Result<(), Box<dyn std::error::Error>> {
        use image::AnimationDecoder;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("static.gif");
        let mut encoder = Box::new(GifskiEncoder::new(path.clone(), 16, 16, 90)?);
        let frame = vec![255; 16 * 16 * 4];
        encoder.push_frame(frame.clone(), 0.)?;
        finish_timeline(
            encoder.as_mut(),
            frame,
            Duration::ZERO,
            Duration::from_millis(3250),
        )?;
        encoder.finish(&mut |_| {})?;
        let frames = image::codecs::gif::GifDecoder::new(std::io::BufReader::new(
            std::fs::File::open(path)?,
        ))?
        .into_frames()
        .collect_frames()?;
        let duration: u32 = frames
            .iter()
            .map(|f| {
                let (n, d) = f.delay().numer_denom_ms();
                n / d
            })
            .sum();
        assert_eq!(duration, 3250);
        Ok(())
    }

    #[test]
    fn recording_cancel_during_finish_never_commits_output()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("cancel.gif");
        let cancelled = Arc::default();
        let mut encoder = Box::new(GifskiEncoder::with_cancel(
            path.clone(),
            16,
            16,
            90,
            Arc::clone(&cancelled),
        )?);
        let tmp = encoder.temp_path().to_owned();
        encoder.push_frame(vec![255; 16 * 16 * 4], 0.)?;
        cancelled.store(true, Ordering::Release);
        assert!(encoder.finish(&mut |_| {}).is_err());
        assert!(!path.exists() && !tmp.exists());
        Ok(())
    }
}
