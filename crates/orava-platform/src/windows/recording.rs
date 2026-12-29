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

const TICK_INTERVAL: Duration = Duration::from_millis(120);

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
    stop_requested: AtomicBool,
    cancel_requested: AtomicBool,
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
            clock.active_elapsed_ms(now)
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
    ReadyToEncode(Box<dyn FrameEncoder>),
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
        on_tick: Box<dyn Fn(RecordSnapshot) + Send + 'static>,
        on_auto_stop: Box<dyn FnOnce() + Send + 'static>,
    ) -> Result<Self, PlatformError> {
        if config.region.width == 0 || config.region.height == 0 {
            return Err(PlatformError::ReadFailed(
                "recording region must have non-zero width and height".to_owned(),
            ));
        }

        let (out_width, out_height) =
            compute_scaled_dimensions(config.region.width, config.region.height, config.scale);

        let encoder: Box<dyn FrameEncoder> = Box::new(GifskiEncoder::new(
            config.output_path.clone(),
            out_width,
            out_height,
            DEFAULT_GIF_QUALITY,
        )?);

        let shared = Arc::new(SharedState {
            clock: Mutex::new(RecordingClock::new(Instant::now())),
            paused: AtomicBool::new(false),
            stop_requested: AtomicBool::new(false),
            cancel_requested: AtomicBool::new(false),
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
        self.shared.stop_requested.store(true, Ordering::Release);
        self.shared.notify();

        let exit = self
            .worker
            .take()
            .ok_or_else(|| PlatformError::WriteFailed("recording thread already stopped".into()))?
            .join()
            .map_err(|_| PlatformError::WriteFailed("recording thread panicked".into()))?;

        match exit {
            CaptureExit::ReadyToEncode(encoder) => encoder.finish(on_progress),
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
            && let Ok(CaptureExit::ReadyToEncode(encoder)) = worker.join()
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
    // 物理像素 DPI 感知作用域：确保多屏异 DPI 与负坐标显示器下 MonitorFromRect / BitBlt 坐标 100% 一致。
    let _dpi = DpiScope::physical().ok();
    let max_duration = Duration::from_secs(u64::from(
        config.max_duration_secs.clamp(1, MAX_RECORD_DURATION_SECS),
    ));

    // WinRT 守卫必须在所有 WGC/D3D11 对象释放后再 drop，因此在独立内层作用域创建 WGC 资源。
    let winrt_scope = WinRtScope::enter();
    let mut wgc_ready = match &winrt_scope {
        Ok(_) => match WgcPipeline::try_new(&config, Arc::clone(&shared)) {
            Ok(pipeline) => Some(pipeline),
            Err(err) => {
                tracing::warn!(error = %err, "WGC/D3D11 capture unavailable, falling back to GDI BitBlt");
                None
            }
        },
        Err(err) => {
            tracing::warn!(error = %err, "WinRT init failed, falling back to GDI BitBlt");
            None
        }
    };

    let _ = ready_tx.send(Ok(()));

    let mut pacer = FramePacer::new(config.fps);
    let mut last_tick = Instant::now();
    let mut last_frame_rgba: Option<Vec<u8>> = None;
    let mut last_pushed_secs: f64 = 0.0;
    let mut auto_stop_cb = Some(on_auto_stop);

    let capture_result: Result<(), PlatformError> = if let Some(mut wgc) = wgc_ready.take() {
        let res = run_wgc_loop(
            &mut wgc,
            &config,
            out_width,
            out_height,
            max_duration,
            &shared,
            &mut encoder,
            &mut pacer,
            &mut last_tick,
            &mut last_frame_rgba,
            &mut last_pushed_secs,
            &on_tick,
            &mut auto_stop_cb,
        );
        wgc.close();
        drop(wgc);
        res
    } else {
        run_gdi_loop(
            &config,
            out_width,
            out_height,
            max_duration,
            &shared,
            &mut encoder,
            &mut pacer,
            &mut last_tick,
            &mut last_frame_rgba,
            &mut last_pushed_secs,
            &on_tick,
            &mut auto_stop_cb,
        )
    };

    drop(winrt_scope);

    if shared.cancel_requested.load(Ordering::Acquire) {
        encoder.cancel();
        return CaptureExit::Cancelled;
    }

    if let Err(err) = capture_result {
        encoder.cancel();
        return CaptureExit::Failed(err);
    }

    // 静态画面补偿：若结束时活跃时间已超过最后一帧时间超过半帧，补推末帧确保总时长与实际录制一致。
    let final_elapsed_secs = {
        let clock = shared
            .clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        clock.active_elapsed(Instant::now()).as_secs_f64()
    };
    if let Some(last_rgba) = last_frame_rgba.take()
        && final_elapsed_secs > last_pushed_secs + 0.04
        && encoder.push_frame(last_rgba, final_elapsed_secs).is_ok()
    {
        shared.frames.fetch_add(1, Ordering::AcqRel);
        shared
            .written_bytes
            .store(encoder.written_bytes(), Ordering::Release);
    }

    CaptureExit::ReadyToEncode(encoder)
}

fn find_monitor_for_region(region: ScreenRect) -> Result<(HMONITOR, ScreenRect), PlatformError> {
    let right = region
        .x
        .checked_add(i32::try_from(region.width).unwrap_or(i32::MAX))
        .unwrap_or(i32::MAX);
    let bottom = region
        .y
        .checked_add(i32::try_from(region.height).unwrap_or(i32::MAX))
        .unwrap_or(i32::MAX);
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
    session: GraphicsCaptureSession,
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

        let wake_shared = Arc::clone(&shared);
        let handler =
            TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |_, _| {
                wake_shared.notify();
                Ok(())
            });
        let _ = frame_pool.FrameArrived(&handler);

        let session = frame_pool
            .CreateCaptureSession(&item)
            .map_err(|e| e.to_string())?;

        // 光标捕获与去除黄色边框均按系统版本能力尽力配置，不支持时优雅忽略。
        let _ = session.SetIsCursorCaptureEnabled(config.capture_cursor);
        let _ = session.SetIsBorderRequired(false);
        session.StartCapture().map_err(|e| e.to_string())?;

        Ok(Self {
            monitor_rect,
            device,
            context,
            frame_pool,
            session,
            staging: None,
        })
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
        while let Ok(frame) = self.frame_pool.TryGetNextFrame() {
            if let Some(prev) = latest.replace(frame) {
                let _ = prev.Close();
            }
        }
        let Some(frame) = latest else {
            return Ok(None);
        };

        let result = (|| -> Result<Option<Vec<u8>>, PlatformError> {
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
            let Some((crop_x, crop_y, crop_w, crop_h)) =
                clamp_region_to_monitor(region, self.monitor_rect, desc.Width, desc.Height)
            else {
                return Ok(None);
            };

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

                let rgba_res = if mapped.pData.is_null() {
                    Err(PlatformError::ReadFailed(
                        "D3D11 Map returned null data pointer".to_owned(),
                    ))
                } else {
                    let stride = mapped.RowPitch as usize;
                    let total_len = stride.saturating_mul(crop_h as usize);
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

    fn close(&mut self) {
        let _ = self.session.Close();
        let _ = self.frame_pool.Close();
        self.staging = None;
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

#[allow(clippy::too_many_arguments)]
fn run_wgc_loop(
    wgc: &mut WgcPipeline,
    config: &RecordConfig,
    out_width: u32,
    out_height: u32,
    max_duration: Duration,
    shared: &Arc<SharedState>,
    encoder: &mut Box<dyn FrameEncoder>,
    pacer: &mut FramePacer,
    last_tick: &mut Instant,
    last_frame_rgba: &mut Option<Vec<u8>>,
    last_pushed_secs: &mut f64,
    on_tick: &dyn Fn(RecordSnapshot),
    auto_stop_cb: &mut Option<Box<dyn FnOnce() + Send + 'static>>,
) -> Result<(), PlatformError> {
    let wait_slice = config.fps.frame_interval().min(Duration::from_millis(50));

    loop {
        if shared.cancel_requested.load(Ordering::Acquire)
            || shared.stop_requested.load(Ordering::Acquire)
        {
            return Ok(());
        }

        let now = Instant::now();
        let (paused, active_elapsed) = {
            let clock = shared
                .clock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (clock.is_paused(), clock.active_elapsed(now))
        };

        if active_elapsed >= max_duration {
            if let Some(cb) = auto_stop_cb.take() {
                cb();
            }
            return Ok(());
        }

        if paused {
            // 暂停期间及时丢弃 WGC 帧池中的新帧，避免堆积并防止恢复后瞬间跳出旧帧。
            while let Ok(frame) = wgc.frame_pool.TryGetNextFrame() {
                let _ = frame.Close();
            }
            if last_tick.elapsed() >= TICK_INTERVAL {
                *last_tick = now;
                on_tick(shared.snapshot());
            }
            shared.wait_timeout(Duration::from_millis(60));
            continue;
        }

        if let Some(rgba) = wgc.try_read_latest_frame(config.region, out_width, out_height)?
            && pacer.should_accept(active_elapsed)
        {
            let ts_secs = active_elapsed.as_secs_f64();
            *last_frame_rgba = Some(rgba.clone());
            encoder.push_frame(rgba, ts_secs)?;
            *last_pushed_secs = ts_secs;
            shared.frames.fetch_add(1, Ordering::AcqRel);
            shared
                .written_bytes
                .store(encoder.written_bytes(), Ordering::Release);
        }

        if last_tick.elapsed() >= TICK_INTERVAL {
            *last_tick = now;
            on_tick(shared.snapshot());
        }

        shared.wait_timeout(wait_slice);
    }
}

#[allow(clippy::too_many_arguments)]
fn run_gdi_loop(
    config: &RecordConfig,
    out_width: u32,
    out_height: u32,
    max_duration: Duration,
    shared: &Arc<SharedState>,
    encoder: &mut Box<dyn FrameEncoder>,
    pacer: &mut FramePacer,
    last_tick: &mut Instant,
    last_frame_rgba: &mut Option<Vec<u8>>,
    last_pushed_secs: &mut f64,
    on_tick: &dyn Fn(RecordSnapshot),
    auto_stop_cb: &mut Option<Box<dyn FnOnce() + Send + 'static>>,
) -> Result<(), PlatformError> {
    let region = config.region;
    let mut gdi = GdiGrabber::new(region)?;
    let wait_slice = config.fps.frame_interval().min(Duration::from_millis(40));

    loop {
        if shared.cancel_requested.load(Ordering::Acquire)
            || shared.stop_requested.load(Ordering::Acquire)
        {
            return Ok(());
        }

        let now = Instant::now();
        let (paused, active_elapsed) = {
            let clock = shared
                .clock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (clock.is_paused(), clock.active_elapsed(now))
        };

        if active_elapsed >= max_duration {
            if let Some(cb) = auto_stop_cb.take() {
                cb();
            }
            return Ok(());
        }

        if !paused && pacer.should_accept(active_elapsed) {
            let rgba = gdi.grab_rgba(config.capture_cursor, out_width, out_height)?;
            let ts_secs = active_elapsed.as_secs_f64();
            *last_frame_rgba = Some(rgba.clone());
            encoder.push_frame(rgba, ts_secs)?;
            *last_pushed_secs = ts_secs;
            shared.frames.fetch_add(1, Ordering::AcqRel);
            shared
                .written_bytes
                .store(encoder.written_bytes(), Ordering::Release);
        }

        if last_tick.elapsed() >= TICK_INTERVAL {
            *last_tick = now;
            on_tick(shared.snapshot());
        }

        shared.wait_timeout(wait_slice);
    }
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
                let _ = DeleteObject(obj);
                let _ = DeleteDC(mem_dc);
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

            let _ = GdiFlush();
            let byte_len = self.stride.saturating_mul(self.region.height as usize);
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
        let x = ci.ptScreenPos.x - region.x - hotspot_x;
        let y = ci.ptScreenPos.y - region.y - hotspot_y;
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
        let excluded = set_window_exclude_from_capture(raw, true);
        let restored = set_window_exclude_from_capture(raw, false);
        // SAFETY: 销毁当前测试创建的私有窗口。
        unsafe { DestroyWindow(hwnd) }?;
        assert!(excluded);
        assert!(restored);
        Ok(())
    }
}
