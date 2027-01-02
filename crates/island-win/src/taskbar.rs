//! UIA 可能跨进程等待 Explorer，所有 COM 对象都留在后台 MTA。
use std::{
    mem::ManuallyDrop,
    ops::Range,
    sync::{
        Arc, LazyLock, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
    },
    thread,
};
use windows::{
    Win32::{
        Foundation::*,
        System::{
            Com::*,
            LibraryLoader::{GetModuleHandleW, GetProcAddress},
            Variant::VARIANT,
        },
        UI::{Accessibility::*, WindowsAndMessaging::*},
    },
    core::{BOOL, Interface, Ref, Result, implement, interface, s, w},
};

pub(super) const CHANGED: u32 = WM_APP + 21;
pub(super) const ZBID_DESKTOP: u32 = 1;

#[derive(Clone, PartialEq, Debug)]
pub(super) struct Gaps {
    // 跨线程只传窗口标识。Explorer 重建后即使空隙相同也要重新核对 Z 序。
    pub window: usize,
    pub bounds: RECT,
    pub left: Range<i32>,
    pub right: Range<i32>,
}

impl Gaps {
    pub fn hwnd(&self) -> HWND {
        HWND(self.window as *mut _)
    }

    pub fn is_current(&self) -> bool {
        let hwnd = self.hwnd();
        let mut rect = RECT::default();
        // SAFETY: 只查 USER32 当前状态，丢弃已隐藏或移位的过期快照。
        unsafe {
            IsWindowVisible(hwnd).as_bool()
                && GetWindowRect(hwnd, &mut rect).is_ok()
                && rect == self.bounds
        }
    }
}

fn owner(hwnd: HWND) -> HWND {
    // SAFETY: 只查询本线程持有的顶层窗，没有所有者时返回空句柄。
    unsafe { GetWindow(hwnd, GW_OWNER) }.unwrap_or_default()
}

fn set_owner(hwnd: HWND, tray: HWND) -> std::result::Result<(), crate::Error> {
    // SAFETY: 只设置本线程 WS_POPUP 的所有者，不改任务栏或将窗口变成子窗。
    unsafe {
        SetLastError(ERROR_SUCCESS);
        let previous = SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, tray.0 as isize);
        if previous == 0 && GetLastError() != ERROR_SUCCESS {
            return Err(windows::core::Error::from_thread().into());
        }
    }
    // Shell 切层时可能拒绝变更，却没有设置 LastError。
    if owner(hwnd) != tray {
        return Err(crate::Error::Check("taskbar owner did not change"));
    }
    Ok(())
}

pub(super) fn sync_owner(windows: [HWND; 2], tray: HWND) -> std::result::Result<(), crate::Error> {
    let [render_owner, input_owner] = windows.map(owner);
    let [render, input] = windows;
    if render_owner != tray {
        set_owner(render, tray)?;
    }
    if input_owner != tray
        && let Err(error) = set_owner(input, tray)
    {
        if render_owner != tray
            && window_band(render) == Some(ZBID_DESKTOP)
            && let Err(rollback) = set_owner(render, render_owner)
        {
            tracing::warn!(%rollback, "restoring render window owner failed");
        }
        return Err(error);
    }
    Ok(())
}

pub(super) fn shares_topmost_band(island: HWND, tray: HWND) -> bool {
    // 仅在置顶且同层时补位，不强行跨越 Shell 的系统层。
    // SAFETY: 只读样式，失效的窗口返回 0。
    (unsafe { GetWindowLongPtrW(tray, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST.0 != 0)
        && window_band(tray)
            .zip(window_band(island))
            .is_none_or(|(a, b)| a == b)
}

pub(super) fn window_band(hwnd: HWND) -> Option<u32> {
    type GetWindowBand = unsafe extern "system" fn(HWND, *mut u32) -> BOOL;
    // 非公开的只读查询，系统未导出时仍按公开的窗口样式与 Z 序判断。
    static QUERY: LazyLock<Option<GetWindowBand>> = LazyLock::new(|| {
        // SAFETY: user32 随进程常驻；仅按 GetWindowBand 的 x64 ABI 调用该具名导出。
        unsafe {
            let dll = GetModuleHandleW(w!("user32.dll")).ok()?;
            let query = GetProcAddress(dll, s!("GetWindowBand"))?;
            Some(std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                GetWindowBand,
            >(query))
        }
    });
    let mut band = 0;
    // SAFETY: HWND 只作查询，输出指向本线程可写的 DWORD。
    unsafe { (*QUERY)?(hwnd, &mut band) }
        .as_bool()
        .then_some(band)
}

#[derive(Default)]
struct Measurement {
    start: Option<RECT>,
    tray: Option<i32>,
    controls: Vec<(RECT, bool)>,
}

impl Measurement {
    fn resolve(&self, previous: &[Gaps], hwnd: HWND, bounds: RECT) -> Option<Gaps> {
        // 悬停和开关菜单都可能暂时替换控件树。窗口或边界改变后不再沿用旧测量。
        let last = previous
            .iter()
            .find(|g| g.hwnd() == hwnd && g.bounds == bounds);
        let (mut left, start_right) = match self.start {
            Some(start) => (bounds.left..start.left, start.right),
            None => {
                let last = last?;
                (last.left.clone(), last.right.start)
            }
        };
        let mut right = start_right;
        let mut tray = self
            .tray
            .or_else(|| last.map(|g| g.right.end))
            .unwrap_or(bounds.right);
        let mut has_tasks = false;
        for &(r, task) in &self.controls {
            // 没有开始按钮时，普通按钮可能来自弹出面板，只认明确的任务项和托盘。
            if self.start.is_none() && !task {
                continue;
            }
            if r.left < left.end {
                left.start = left.start.max(r.right.min(left.end));
            }
            if r.right > start_right && r.left < tray {
                has_tasks |= task && r.left >= left.end;
                right = right.max(r.right);
            }
        }
        // 缺窗口列表或托盘时，右侧只沿用上次空隙与本次可见范围的交集。
        // 搜索框和任务视图不能单独证明它们右边就有空位。
        if self.start.is_none() || self.tray.is_none() || !has_tasks {
            if let Some(last) = last {
                // 仅剩开始按钮时，不能据此认为左侧小组件已经移走。
                if self.controls.is_empty() && self.tray.is_none() {
                    left.start = last.left.start.min(left.end);
                }
                right = right.max(last.right.start);
                tray = tray.min(last.right.end);
            } else {
                right = tray;
            }
        }
        Some(Gaps {
            window: hwnd.0 as usize,
            bounds,
            left,
            right: right.min(tray)..tray,
        })
    }
}

fn measure(uia: &IUIAutomation, root: &IUIAutomationElement, bounds: RECT) -> Result<Measurement> {
    let mut reading = Measurement::default();
    // SAFETY: 缓存和元素都在当前 MTA 内使用；一次读取子树，只取布局属性，不读取窗口标题。
    unsafe {
        let cache = uia.CreateCacheRequest()?;
        for id in [
            UIA_ControlTypePropertyId,
            UIA_ClassNamePropertyId,
            UIA_AutomationIdPropertyId,
            UIA_BoundingRectanglePropertyId,
        ] {
            cache.AddProperty(id)?;
        }
        cache.SetAutomationElementMode(AutomationElementMode_None)?;
        let nodes =
            root.FindAllBuildCache(TreeScope_Descendants, &uia.CreateTrueCondition()?, &cache)?;
        for i in 0..nodes.Length()? {
            let e = nodes.GetElement(i)?;
            let r = e.CachedBoundingRectangle()?;
            if r.left >= r.right
                || r.top >= r.bottom
                || r.right <= bounds.left
                || r.left >= bounds.right
                || r.bottom <= bounds.top
                || r.top >= bounds.bottom
            {
                continue;
            }
            let class = e.CachedClassName()?;
            let id = e.CachedAutomationId()?;
            if class == "TrayNotifyWnd" || id == "SystemTrayIcon" || id == "NotifyItemIcon" {
                reading.tray = Some(reading.tray.unwrap_or(bounds.right).min(r.left));
            } else if id == "StartButton" || class == "Start" {
                reading.start = Some(r);
            } else {
                let task =
                    class == "Taskbar.TaskListButtonAutomationPeer" || class == "MSTaskListWClass";
                if task
                    || [
                        UIA_ButtonControlTypeId,
                        UIA_ListItemControlTypeId,
                        UIA_EditControlTypeId,
                        UIA_SplitButtonControlTypeId,
                    ]
                    .contains(&e.CachedControlType()?)
                    || class.to_string().contains("AugmentedEntryPoint")
                {
                    reading.controls.push((r, task));
                }
            }
        }
    }
    Ok(reading)
}

// SAFETY: 与 IUIAutomationPropertyChangedEventHandler 的 IID 和 ABI 一致。windows 0.62.2
// 生成的回调会析构按值传入的 [in] VARIANT，导致 UIA 再次释放边界 SAFEARRAY。
// ManuallyDrop 只去除析构，内存布局不变，参数仍由 UIA 持有。
#[interface("40cd37d4-c756-4b0c-8c6f-bddfeeb13b50")]
unsafe trait BorrowedPropertyHandler: windows::core::IUnknown {
    fn changed(
        &self,
        sender: Ref<IUIAutomationElement>,
        id: UIA_PROPERTY_ID,
        value: ManuallyDrop<VARIANT>,
    ) -> Result<()>;
}

#[implement(IUIAutomationStructureChangedEventHandler, BorrowedPropertyHandler)]
pub(super) struct Changed(pub(super) Weak<SyncSender<()>>);

impl Changed {
    fn wake(&self) -> Result<()> {
        if let Some(tx) = self.0.upgrade() {
            let _ = tx.try_send(());
        }
        Ok(())
    }
}

impl IUIAutomationStructureChangedEventHandler_Impl for Changed_Impl {
    fn HandleStructureChangedEvent(
        &self,
        _: Ref<IUIAutomationElement>,
        _: StructureChangeType,
        _: *const SAFEARRAY,
    ) -> Result<()> {
        self.wake()
    }
}

impl BorrowedPropertyHandler_Impl for Changed_Impl {
    // SAFETY: UIA 在调用期间借出参数，通知只投递信号，不访问或保存参数。
    unsafe fn changed(
        &self,
        _: Ref<IUIAutomationElement>,
        _: UIA_PROPERTY_ID,
        _: ManuallyDrop<VARIANT>,
    ) -> Result<()> {
        self.wake()
    }
}

struct State {
    active: AtomicBool,
    latest: Mutex<Option<Vec<Gaps>>>,
}

pub(super) struct Watcher {
    signal: Arc<SyncSender<()>>,
    state: Arc<State>,
}

impl Watcher {
    pub fn start(target: HWND) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel(1);
        let signal = Arc::new(tx);
        let state = Arc::new(State {
            active: AtomicBool::new(false),
            latest: Mutex::new(None),
        });
        let changed = Changed(Arc::downgrade(&signal));
        let worker = state.clone();
        let target = target.0 as usize;
        thread::Builder::new()
            .name("Island taskbar".into())
            .spawn(move || {
                // SAFETY: 新线程独占 COM 初始化，监听退出后先释放接口再结束 MTA。
                unsafe {
                    if CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() {
                        if let Err(error) = watch(HWND(target as *mut _), worker, changed, rx) {
                            tracing::warn!(%error, "taskbar detection unavailable");
                        }
                        CoUninitialize();
                    }
                }
            })?;
        let watcher = Self { signal, state };
        watcher.refresh();
        Ok(watcher)
    }

    pub fn refresh(&self) {
        let _ = self.signal.try_send(());
    }

    pub fn active(&self) -> bool {
        self.state.active.load(Ordering::Acquire)
    }

    pub fn set_active(&self, active: bool) {
        if self.state.active.swap(active, Ordering::AcqRel) != active {
            self.refresh();
        }
    }

    pub fn take(&self) -> Option<Vec<Gaps>> {
        self.state
            .latest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }
}

fn watch(target: HWND, state: Arc<State>, changed: Changed, rx: mpsc::Receiver<()>) -> Result<()> {
    // SAFETY: 仅在此线程订阅和撤销；回调只合并信号，既不保留 UIA 参数也不访问宿主窗口。
    unsafe {
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        let structure: IUIAutomationStructureChangedEventHandler = changed.into();
        let property: IUIAutomationPropertyChangedEventHandler = structure.cast()?;
        let unsubscribe = |root: &IUIAutomationElement| {
            let _ = uia.RemovePropertyChangedEventHandler(root, &property);
            let _ = uia.RemoveStructureChangedEventHandler(root, &structure);
        };
        let mut subscribed: Vec<(HWND, IUIAutomationElement)> = Vec::new();
        let mut previous = Vec::new();
        while rx.recv().is_ok() {
            let active = state.active.load(Ordering::Acquire);
            let mut next = Vec::new();
            let mut windows = Vec::new();
            for class in [w!("Shell_TrayWnd"), w!("Shell_SecondaryTrayWnd")] {
                let mut last = None;
                while let Ok(hwnd) = FindWindowExW(None, last, class, None) {
                    last = Some(hwnd);
                    windows.push(hwnd);
                }
            }
            subscribed.retain(|(hwnd, root)| {
                let keep = active && windows.contains(hwnd);
                if !keep {
                    unsubscribe(root);
                }
                keep
            });
            for &hwnd in &windows {
                let mut bounds = RECT::default();
                if !IsWindowVisible(hwnd).as_bool() || GetWindowRect(hwnd, &mut bounds).is_err() {
                    continue;
                }
                let root = uia.ElementFromHandle(hwnd);
                if let Ok(root) = &root
                    && active
                    && !subscribed.iter().any(|(h, _)| *h == hwnd)
                {
                    // 订阅只影响后续通知。撤销半订阅后仍测量本次，前台或环境变化时重试。
                    let result = uia
                        .AddStructureChangedEventHandler(root, TreeScope_Subtree, None, &structure)
                        .and_then(|()| {
                            uia.AddPropertyChangedEventHandlerNativeArray(
                                root,
                                TreeScope_Subtree,
                                None,
                                &property,
                                &[UIA_BoundingRectanglePropertyId],
                            )
                        });
                    if let Err(error) = result {
                        unsubscribe(root);
                        tracing::debug!(%error, "taskbar subscription unavailable");
                    } else {
                        subscribed.push((hwnd, root.clone()));
                    }
                }
                let reading = root
                    .and_then(|root| measure(&uia, &root, bounds))
                    .unwrap_or_else(|error| {
                        tracing::debug!(%error, "taskbar measurement unavailable");
                        Measurement::default()
                    });
                if let Some(gaps) = reading.resolve(&previous, hwnd, bounds) {
                    next.push(gaps);
                }
            }
            if next != previous {
                previous = next;
                let pending = state
                    .latest
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .replace(previous.clone())
                    .is_some();
                if !pending && PostMessageW(Some(target), CHANGED, WPARAM(0), LPARAM(0)).is_err() {
                    break;
                }
            }
        }
        for (_, root) in subscribed {
            unsubscribe(&root);
        }
    }
    Ok(())
}

#[test]
fn incomplete_taskbar_snapshot_only_reuses_known_space() {
    let rect = |left, right| RECT {
        left,
        right,
        top: 1000,
        bottom: 1048,
    };
    let bounds = rect(0, 1920);
    let hwnd = HWND::default();
    let search = (rect(644, 800), false);
    let tasks = (rect(800, 1176), true);
    let mut reading = Measurement {
        start: Some(rect(600, 644)),
        tray: Some(1680),
        controls: vec![(rect(30, 601), false), search],
    };
    let partial = reading.resolve(&[], hwnd, bounds).unwrap();
    assert!(partial.left.is_empty() && partial.right.is_empty());

    reading.controls = vec![
        tasks,
        search,
        (rect(0, 160), false),
        (rect(1176, 1220), false),
    ];
    let complete = reading.resolve(&[], hwnd, bounds).unwrap();
    assert_eq!(complete.left, 160..600);
    assert_eq!(complete.right, 1220..1680);
    let previous = [complete];

    // 缺少开始按钮时忽略菜单项，仍给确实读到的任务按钮和托盘留出位置。
    let popup = Measurement {
        start: None,
        tray: Some(1450),
        controls: vec![(rect(0, 1680), false), (rect(1200, 1300), true)],
    };
    let partial = popup.resolve(&previous, hwnd, bounds).unwrap();
    assert_eq!(partial.left, 160..600);
    assert_eq!(partial.right, 1300..1450);
    let only_start = Measurement {
        start: reading.start,
        ..Default::default()
    };
    assert_eq!(
        only_start.resolve(&previous, hwnd, bounds),
        Some(previous[0].clone())
    );

    // 只缺窗口列表时仍处理左侧新增的小组件和右侧变宽的托盘。
    reading.controls = vec![search, (rect(0, 240), false)];
    reading.tray = Some(1540);
    let partial = reading.resolve(&previous, hwnd, bounds).unwrap();
    assert_eq!(partial.left, 240..600);
    assert_eq!(partial.right, 1220..1540);

    // 只缺托盘时，右侧仍须让出新按钮；完整测量可以重新扩大空隙。
    reading.tray = None;
    reading.controls = vec![(rect(800, 1300), true)];
    assert_eq!(
        reading.resolve(&previous, hwnd, bounds).unwrap().right,
        1300..1680
    );
    reading.tray = Some(1700);
    reading.controls = vec![tasks];
    assert_eq!(
        reading.resolve(&previous, hwnd, bounds).unwrap().right,
        1176..1700
    );
}

#[test]
fn taskbar_menu_keeps_only_the_same_taskbars_last_gaps() {
    let bounds = RECT {
        left: 0,
        top: 1032,
        right: 1920,
        bottom: 1080,
    };
    let last = Gaps {
        window: 1,
        bounds,
        left: 160..600,
        right: 1220..1680,
    };
    let hwnd = last.hwnd();
    let previous = std::slice::from_ref(&last);
    let missing = Measurement::default();
    assert_eq!(missing.resolve(&[], hwnd, bounds), None);
    assert_eq!(
        missing.resolve(previous, hwnd, bounds).as_ref(),
        Some(&last)
    );
    assert_eq!(missing.resolve(previous, HWND(2 as *mut _), bounds), None);
    let moved = RECT {
        top: 1020,
        ..bounds
    };
    assert_eq!(missing.resolve(previous, hwnd, moved), None);

    // 菜单关闭后如果两侧都确实被占满，不得用更早的宽空隙覆盖新结果。
    let crowded = Measurement {
        start: Some(RECT {
            left: 0,
            right: 44,
            ..bounds
        }),
        tray: Some(1680),
        controls: vec![(
            RECT {
                left: 44,
                right: 1680,
                ..bounds
            },
            true,
        )],
    }
    .resolve(previous, hwnd, bounds)
    .unwrap();
    assert!(crowded.left.is_empty() && crowded.right.is_empty());
    assert_eq!(
        missing
            .resolve(std::slice::from_ref(&crowded), hwnd, bounds)
            .as_ref(),
        Some(&crowded)
    );
}

#[test]
fn property_callback_leaves_the_variant_owned_by_uia() -> Result<()> {
    let (tx, rx) = mpsc::sync_channel(1);
    let signal = Arc::new(tx);
    let handler: IUIAutomationStructureChangedEventHandler =
        Changed(Arc::downgrade(&signal)).into();
    let property: IUIAutomationPropertyChangedEventHandler = handler.cast()?;
    // 用独占弱引用的 COM 对象观测错误的 VariantClear，失败时不再释放悬空对象。
    let owner: IUIAutomationStructureChangedEventHandler = Changed(Arc::downgrade(&signal)).into();
    let value = ManuallyDrop::new(VARIANT::from(owner.cast::<windows::core::IUnknown>()?));
    drop(owner);
    // SAFETY: 直接调用本地 COM 回调，sender 不被解引用，VARIANT 的所有权属于本测试。
    unsafe { property.HandlePropertyChangedEvent(None, UIA_BoundingRectanglePropertyId, &value)? };
    assert!(rx.try_recv().is_ok());
    assert_eq!(Arc::weak_count(&signal), 2);
    drop(ManuallyDrop::into_inner(value));
    assert_eq!(Arc::weak_count(&signal), 1);
    Ok(())
}
