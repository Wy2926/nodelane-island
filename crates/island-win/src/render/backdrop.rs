//! 桌面采样：独立后台线程按可见岛轮廓裁剪抓取桌面，再交给 GPU 做模糊/折射。
//! 只在亚克力/液态玻璃材质可见时启动；抓取失败或回退纯黑时立即停止线程并释放纹理。
use super::created;
use std::{
    ffi::c_void,
    mem::size_of,
    ptr,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use windows::Win32::{
    Foundation::{HWND, RECT},
    Graphics::{
        Direct3D11::*,
        Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
        Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
            DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC, HGDIOBJ, ReleaseDC,
            SRCCOPY, SelectObject,
        },
    },
    UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
    UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetForegroundWindow, GetSystemMetrics, GetWindowLongPtrW, IsWindowVisible,
        SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
        SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WS_EX_TOOLWINDOW,
    },
};

const CAPTURE_INTERVAL: Duration = Duration::from_millis(66);
/// 采样范围包含所有可见胶囊的外扩包围盒；异常多屏跨度直接回退，避免分配超大 DIB。
const MAX_CAPTURE_PIXELS: i64 = 4_000_000;

#[derive(Clone)]
pub(super) struct Binding {
    pub srv: ID3D11ShaderResourceView,
    /// 着色器把画布局部像素映射到桌面裁剪纹理 UV 的仿射参数。
    pub map: [f32; 4],
    pub generation: u32,
    pub scale: f32,
}

struct Frame {
    texture: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
    rect: RECT,
    width: u32,
    height: u32,
}

struct Request {
    active: bool,
    stop: bool,
    rect: RECT,
}

struct Captured {
    rect: RECT,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

struct Shared {
    request: Mutex<Request>,
    wake: Condvar,
    frame: Mutex<Option<Captured>>,
    delivered: AtomicBool,
    /// 当前渲染窗口；抓取期间临时排除自身，结束后恢复。
    hwnd: isize,
    /// 用户开启「截图中隐藏」时的持久排除状态。
    persistent_hidden: AtomicBool,
    /// 串行化持久开关与抓取期间的临时捕获排除切换。
    affinity: Mutex<()>,
}

pub(super) struct Backdrop {
    device: ID3D11Device,
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
    active: bool,
    frame: Option<Frame>,
    generation: u32,
    capture_rect: RECT,
}

impl Backdrop {
    pub fn new(device: ID3D11Device, hwnd: HWND) -> Self {
        Self {
            device,
            shared: Arc::new(Shared {
                request: Mutex::new(Request {
                    active: false,
                    stop: false,
                    rect: RECT::default(),
                }),
                wake: Condvar::new(),
                frame: Mutex::new(None),
                delivered: AtomicBool::new(false),
                hwnd: hwnd.0 as isize,
                persistent_hidden: AtomicBool::new(false),
                affinity: Mutex::new(()),
            }),
            worker: None,
            active: false,
            frame: None,
            generation: 0,
            capture_rect: RECT::default(),
        }
    }

    pub fn set_active(&mut self, active: bool) {
        if self.active == active {
            return;
        }
        self.active = active;
        if active {
            if live_capture_enabled() && self.worker.is_none() {
                let shared = self.shared.clone();
                self.worker = thread::Builder::new()
                    .name("island.backdrop".into())
                    .spawn(move || capture_loop(shared))
                    .ok();
            }
            let mut request = self.shared.request.lock().unwrap();
            request.active = true;
            request.stop = false;
            request.rect = self.capture_rect;
            self.shared.wake.notify_all();
        } else {
            self.stop_worker();
            self.frame = None;
        }
    }

    fn stop_worker(&mut self) {
        if let Some(worker) = self.worker.take() {
            {
                let mut request = self.shared.request.lock().unwrap();
                request.active = false;
                request.stop = true;
                request.rect = self.capture_rect;
            }
            self.shared.wake.notify_all();
            let _ = worker.join();
        }
        self.shared.delivered.store(false, Ordering::Release);
        *self.shared.frame.lock().unwrap() = None;
    }

    /// 「截图中隐藏」开关是唯一的持久捕获排除来源；抓取时的临时排除只在后台线程内短暂生效。
    pub fn set_capture_hidden(&self, hide: bool) {
        let _guard = self.shared.affinity.lock().unwrap();
        self.shared.persistent_hidden.store(hide, Ordering::Release);
        if let Err(error) = set_affinity(HWND(self.shared.hwnd as *mut _), hide) {
            tracing::warn!(%error, "screenshot exclusion failed");
        }
    }

    /// 接收本轮绘制需要的屏幕裁剪范围；变化时立即唤醒后台采样线程。
    pub fn set_capture_rect(&mut self, rect: RECT) {
        if !self.active || self.worker.is_none() {
            return;
        }
        if rect.left == self.capture_rect.left
            && rect.top == self.capture_rect.top
            && rect.right == self.capture_rect.right
            && rect.bottom == self.capture_rect.bottom
        {
            return;
        }
        self.capture_rect = rect;
        let mut request = self.shared.request.lock().unwrap();
        request.rect = rect;
        self.shared.wake.notify_all();
    }

    /// 把后台线程最新采样上传为 GPU 纹理；有变化时返回 true。
    pub fn poll(&mut self, context: &ID3D11DeviceContext, _now: std::time::Instant) -> bool {
        if !self.active || self.worker.is_none() {
            return false;
        }
        if !self.shared.delivered.swap(false, Ordering::AcqRel) {
            return false;
        }
        let Some(captured) = self.shared.frame.lock().unwrap().take() else {
            return false;
        };
        self.upload(context, captured)
    }

    fn upload(&mut self, context: &ID3D11DeviceContext, captured: Captured) -> bool {
        let reuse = self
            .frame
            .as_ref()
            .is_some_and(|frame| frame.width == captured.width && frame.height == captured.height);
        if !reuse {
            let desc = texture_desc(captured.width, captured.height, D3D11_USAGE_DEFAULT);
            let Ok(texture) =
                created(|out| unsafe { self.device.CreateTexture2D(&desc, None, Some(out)) })
            else {
                return false;
            };
            let Ok(srv) = created(|out| unsafe {
                self.device
                    .CreateShaderResourceView(&texture, None, Some(out))
            }) else {
                return false;
            };
            self.frame = Some(Frame {
                texture,
                srv,
                rect: captured.rect,
                width: captured.width,
                height: captured.height,
            });
        }
        let Some(frame) = self.frame.as_mut() else {
            return false;
        };
        // SAFETY: 源缓冲尺寸为 width × height × 4，按 width × 4 行距一次性更新纹理。
        unsafe {
            context.UpdateSubresource(
                &frame.texture,
                0,
                None,
                captured.pixels.as_ptr().cast(),
                captured.width * 4,
                0,
            );
        }
        frame.rect = captured.rect;
        self.generation = self.generation.wrapping_add(1);
        true
    }

    pub fn binding(&self, center: (f32, f32), canvas: (f32, f32), scale: f32) -> Option<Binding> {
        if !self.active {
            return None;
        }
        let frame = self.frame.as_ref()?;
        if !in_rect(center, frame.rect) {
            return None;
        }
        let width = (frame.rect.right - frame.rect.left) as f32;
        let height = (frame.rect.bottom - frame.rect.top) as f32;
        if width <= 0. || height <= 0. {
            return None;
        }
        let left = frame.rect.left as f32;
        let top = frame.rect.top as f32;
        Some(Binding {
            srv: frame.srv.clone(),
            map: [
                (canvas.0 - left) / width,
                (canvas.1 - top) / height,
                1. / width,
                1. / height,
            ],
            generation: self.generation,
            scale,
        })
    }

    #[cfg(test)]
    pub fn set_test_frame(&mut self, rect: RECT, width: u32, height: u32, bgra: &[u8]) {
        let desc = texture_desc(width, height, D3D11_USAGE_IMMUTABLE);
        let data = D3D11_SUBRESOURCE_DATA {
            pSysMem: bgra.as_ptr().cast(),
            SysMemPitch: width * 4,
            SysMemSlicePitch: 0,
        };
        let texture =
            created(|out| unsafe { self.device.CreateTexture2D(&desc, Some(&data), Some(out)) })
                .expect("test backdrop texture");
        let srv = created(|out| unsafe {
            self.device
                .CreateShaderResourceView(&texture, None, Some(out))
        })
        .expect("test backdrop view");
        self.active = true;
        self.generation = 1;
        self.frame = Some(Frame {
            texture,
            srv,
            rect,
            width,
            height,
        });
    }
}

impl Drop for Backdrop {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

fn texture_desc(width: u32, height: u32, usage: D3D11_USAGE) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: usage,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    }
}

/// 截图/录屏覆盖层位于前台时暂停采样，避免给渲染窗切换捕获亲和性而影响正在进行的截图。
fn capture_overlay_active() -> bool {
    // SAFETY: 只查询当前线程所属桌面上的前台窗口样式，不持有任何窗口引用。
    unsafe {
        let hwnd = GetForegroundWindow();
        !hwnd.0.is_null()
            && overlay_foreground(
                IsWindowVisible(hwnd).as_bool(),
                GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32,
            )
    }
}

fn overlay_foreground(visible: bool, ex_style: u32) -> bool {
    visible && (ex_style & WS_EX_TOOLWINDOW.0) != 0
}

fn live_capture_enabled() -> bool {
    !cfg!(test) || std::env::var_os("ISLAND_LIVE_CAPTURE").is_some()
}

fn set_affinity(hwnd: HWND, hide: bool) -> windows::core::Result<()> {
    let mode = if hide {
        WDA_EXCLUDEFROMCAPTURE
    } else {
        WDA_NONE
    };
    // SAFETY: hwnd 属于本进程的渲染窗口，只在持有 affinity 锁时切换其显示亲和性。
    unsafe { SetWindowDisplayAffinity(hwnd, mode) }
}

struct Dib {
    mem: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut c_void,
    width: i32,
    height: i32,
}

impl Drop for Dib {
    fn drop(&mut self) {
        // SAFETY: 资源都在同一后台采样线程创建并配对释放。
        unsafe {
            let _ = SelectObject(self.mem, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.mem);
        }
    }
}

fn capture_loop(shared: Arc<Shared>) {
    // SAFETY: 采样线程按物理像素坐标读取桌面，与主进程 PMv2 视图一致。
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let mut screen = unsafe { GetDC(None) };
    while screen.is_invalid() {
        let request = shared.request.lock().unwrap();
        let (request, _) = shared.wake.wait_timeout(request, CAPTURE_INTERVAL).unwrap();
        if request.stop {
            return;
        }
        drop(request);
        // SAFETY: 重试获取桌面 DC，直到桌面可访问或收到停止信号。
        screen = unsafe { GetDC(None) };
    }
    let mut dib: Option<Dib> = None;
    let mut last_pixels: Vec<u8> = Vec::new();
    let mut last_rect = RECT::default();
    loop {
        let rect = {
            let mut request = shared.request.lock().unwrap();
            loop {
                if request.stop {
                    // SAFETY: screen 由本线程释放。
                    unsafe {
                        let _ = ReleaseDC(None, screen);
                    }
                    return;
                }
                let width = request.rect.right - request.rect.left;
                let height = request.rect.bottom - request.rect.top;
                if request.active && width >= 2 && height >= 2 {
                    break request.rect;
                }
                request = shared.wake.wait(request).unwrap();
            }
        };
        let rect = clamp_rect(rect);
        let hwnd = HWND(shared.hwnd as *mut _);
        let captured = if capture_overlay_active() {
            None
        } else {
            let _guard = shared.affinity.lock().unwrap();
            let persistent = shared.persistent_hidden.load(Ordering::Acquire);
            let temporary = !persistent && set_affinity(hwnd, true).is_ok();
            if !persistent && !temporary {
                None
            } else {
                let captured = capture_once(screen, &mut dib, rect);
                if temporary && !shared.persistent_hidden.load(Ordering::Acquire) {
                    let _ = set_affinity(hwnd, false);
                }
                captured
            }
        };
        if let Some(captured) = captured {
            let changed = captured.rect.left != last_rect.left
                || captured.rect.top != last_rect.top
                || captured.rect.right != last_rect.right
                || captured.rect.bottom != last_rect.bottom
                || captured.pixels != last_pixels;
            if changed {
                last_rect = captured.rect;
                last_pixels.clone_from(&captured.pixels);
                *shared.frame.lock().unwrap() = Some(captured);
                shared.delivered.store(true, Ordering::Release);
            }
        }
        let request = shared.request.lock().unwrap();
        let _ = shared.wake.wait_timeout(request, CAPTURE_INTERVAL);
    }
}

fn capture_once(screen: HDC, dib: &mut Option<Dib>, rect: RECT) -> Option<Captured> {
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if width < 2 || height < 2 || i64::from(width) * i64::from(height) > MAX_CAPTURE_PIXELS {
        return None;
    }
    let stale = dib
        .as_ref()
        .is_some_and(|dib| dib.width != width || dib.height != height);
    if stale {
        *dib = None;
    }
    if dib.is_none() {
        // SAFETY: 创建与 screen 兼容的内存 DC 和 32 位自上而下 DIB，失败时返回 None 等待重试。
        unsafe {
            let mem = CreateCompatibleDC(Some(screen));
            if mem.is_invalid() {
                return None;
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = ptr::null_mut();
            let Ok(bitmap) =
                CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                let _ = DeleteDC(mem);
                return None;
            };
            if bits.is_null() {
                let _ = DeleteDC(mem);
                let _ = DeleteObject(bitmap.into());
                return None;
            }
            let old = SelectObject(mem, bitmap.into());
            *dib = Some(Dib {
                mem,
                bitmap,
                old,
                bits,
                width,
                height,
            });
        }
    }
    let surface = dib.as_ref()?;
    // SAFETY: 目标 DIB 已按 width/height 创建，源矩形已裁剪到虚拟桌面内。
    unsafe {
        BitBlt(
            surface.mem,
            0,
            0,
            width,
            height,
            Some(screen),
            rect.left,
            rect.top,
            SRCCOPY,
        )
        .ok()?;
    }
    let len = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    let mut pixels = vec![0u8; len];
    // SAFETY: DIB 像素缓冲在捕获期间有效，长度按 32bpp 上界计算。
    unsafe {
        ptr::copy_nonoverlapping(surface.bits.cast::<u8>(), pixels.as_mut_ptr(), len);
    }
    Some(Captured {
        rect,
        width: width as u32,
        height: height as u32,
        pixels,
    })
}

fn clamp_rect(rect: RECT) -> RECT {
    // SAFETY: 只读取虚拟桌面边界。
    let (left, top, width, height) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    RECT {
        left: rect.left.max(left),
        top: rect.top.max(top),
        right: rect.right.min(left + width),
        bottom: rect.bottom.min(top + height),
    }
}

fn in_rect(point: (f32, f32), rect: RECT) -> bool {
    point.0 >= rect.left as f32
        && point.0 < rect.right as f32
        && point.1 >= rect.top as f32
        && point.1 < rect.bottom as f32
}

#[cfg(test)]
mod tests {
    use super::overlay_foreground;
    use windows::Win32::UI::WindowsAndMessaging::{
        WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    };

    #[test]
    fn screenshot_tool_overlays_pause_backdrop_sampling() {
        // Windows 截图工具与 QQ 截图覆盖层均为可见的无任务栏顶层工具窗。
        let overlay = WS_EX_NOREDIRECTIONBITMAP.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0;
        assert!(overlay_foreground(true, overlay));
        assert!(!overlay_foreground(false, overlay));
        assert!(!overlay_foreground(
            true,
            WS_EX_NOREDIRECTIONBITMAP.0 | WS_EX_TOPMOST.0
        ));
    }
}
