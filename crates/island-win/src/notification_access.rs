//! 仅在用户点击后，由宿主的 STA 窗口线程发起 Windows 通知授权。
use island_core::prefs::window::NotificationAccess;
use std::sync::Arc;
use windows::{
    UI::Notifications::Management::{
        UserNotificationListener, UserNotificationListenerAccessStatus as Status,
    },
    Win32::{
        Foundation::{APPMODEL_ERROR_NO_PACKAGE, ERROR_INSUFFICIENT_BUFFER},
        Storage::Packaging::Appx::GetCurrentPackageFullName,
        System::SystemInformation::{GetVersionExW, OSVERSIONINFOW},
    },
    core::HRESULT,
};

// 第二个参数表示 Windows 已明确报告无读取权限；接口调用失败不等同于用户拒绝。
pub(crate) type Reply = Arc<dyn Fn(NotificationAccess, bool) + Send + Sync>;
type Access = Result<Status, HRESULT>;

fn describe(status: Access) -> String {
    match status {
        Ok(Status::Allowed) => "Allowed (1)".into(),
        Ok(Status::Denied) => "Denied (2)".into(),
        Ok(Status::Unspecified) => "Unspecified (0)".into(),
        Ok(other) => format!("Unknown ({})", other.0),
        Err(code) => format!("HRESULT {code}"),
    }
}

fn denied(access: Access) -> bool {
    access.is_ok_and(|status| status != Status::Allowed)
}

fn finish(reply: &Reply, before: Access, request: Access, after: Access) {
    // 申请和复查之间可能重新获准。先清除失权前的待发内容，再唤醒订阅。
    if denied(request) && after == Ok(Status::Allowed) {
        reply(NotificationAccess::Requesting, true);
    }
    let summary = match (request, after) {
        (Err(code), Ok(Status::Allowed)) => format!("已允许读取通知，但申请接口返回 {code}。"),
        (Err(code), _) => format!("申请失败（{code}）。请复制诊断信息。"),
        (_, Err(code)) => format!("无法复核通知权限（{code}）。请复制诊断信息。"),
        (_, Ok(Status::Allowed)) => "Windows 已允许读取通知。请等插件就绪后再测试新通知。".into(),
        (_, Ok(Status::Denied)) => "Windows 已拒绝读取通知。请检查系统隐私设置。".into(),
        (_, Ok(Status::Unspecified)) => "Windows 尚未确认是否允许读取通知，可再次申请。".into(),
        (_, Ok(other)) => format!("Windows 返回未知权限状态（{}）。请复制诊断信息。", other.0),
    };
    let details = format!(
        "GetAccessStatus (before) = {}\nRequestAccessAsync = {}\nGetAccessStatus (after) = {}",
        describe(before),
        describe(request),
        describe(after),
    );
    reply(complete(summary, details), denied(after.or(request)));
}

fn complete(summary: String, result: String) -> NotificationAccess {
    let mut version = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: 结构体已填写大小，输出仅作诊断，不参与系统版本判断。
    let build = match unsafe { GetVersionExW(&mut version) } {
        Ok(()) => version.dwBuildNumber.to_string(),
        Err(error) => format!("HRESULT {}", error.code()),
    };
    // SAFETY: 零容量只查询是否有包身份，不获取或复制包名。
    let identity = match unsafe { GetCurrentPackageFullName(&mut 0, None) } {
        APPMODEL_ERROR_NO_PACKAGE => "None".into(),
        ERROR_INSUFFICIENT_BUFFER => "Present".into(),
        error => format!("Win32 {}", error.0),
    };
    let version = env!("CARGO_PKG_VERSION");
    let details = format!(
        "NodeLane Island {version} | Windows Build {build}\nPackageIdentity = {identity}\n{result}"
    );
    NotificationAccess::Complete {
        summary: summary.into(),
        details: details.into(),
    }
}

pub(crate) fn request(reply: Reply) {
    let listener = match UserNotificationListener::Current() {
        Ok(listener) => listener,
        Err(error) => {
            let code = error.code();
            let hint = format!("无法获取通知监听器（{code}）。请复制诊断信息。");
            let details = format!("UserNotificationListener.Current = HRESULT {code}");
            return reply(complete(hint, details), false);
        }
    };
    let before = listener.GetAccessStatus().map_err(|e| e.code());
    if denied(before) {
        // 不等系统对话框关闭就撤回旧内容。再次获准后由后台重建基线。
        reply(NotificationAccess::Requesting, true);
    }
    let request = listener.RequestAccessAsync();
    let done = move |result: windows::core::Result<Status>| {
        let result = result.map_err(|e| e.code());
        // WinRT 回执可能在另一线程，不能复用 UI 线程的监听器。
        let after = UserNotificationListener::Current()
            .and_then(|current| current.GetAccessStatus())
            .map_err(|e| e.code());
        finish(&reply, before, result, after);
    };
    // when 同时处理同步完成与异步回执，UI 不等待用户响应。
    if let Err(error) = request.and_then(|op| op.when(done.clone())) {
        done(Err(error));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mailbox::{self, Message};
    use windows::Win32::Foundation::E_ACCESSDENIED;

    #[test]
    fn coalesced_requests_can_retry_and_follow_effective_access() {
        let (ui, rx) = mailbox::channel(&Arc::default()).unwrap();
        let allowed = Ok(Status::Allowed);
        let denied = Ok(Status::Denied);
        let error = Err(E_ACCESSDENIED);
        assert_eq!(describe(error), "HRESULT 0x80070005");
        for (request, after, hint, changes) in [
            (error, denied, "申请失败", &[true][..]),
            (allowed, error, "无法复核", &[false]),
            (denied, error, "无法复核", &[true]),
            (allowed, Ok(Status::Unspecified), "尚未确认", &[true]),
            (allowed, denied, "已拒绝", &[true]),
            (denied, allowed, "已允许", &[true, false]),
        ] {
            let (tx, events) = std::sync::mpsc::sync_channel(2);
            ui.request_notification_access(move |lost| tx.try_send(lost).unwrap())
                .unwrap();
            ui.clone()
                .request_notification_access(|_| panic!("重复申请"))
                .unwrap();
            assert_eq!(ui.notification_access(), NotificationAccess::Requesting);
            let mut batch = Vec::new();
            rx.batch(&mut batch).unwrap();
            let [Message::RequestNotificationAccess(reply)] = batch.as_slice() else {
                panic!("每轮应当只有一个申请");
            };
            finish(reply, allowed, request, after);
            assert!(events.try_iter().eq(changes.iter().copied()));
            let NotificationAccess::Complete { summary, details } = ui.notification_access() else {
                panic!("缺少授权诊断");
            };
            assert!(summary.contains(hint));
            assert!(details.contains("GetAccessStatus (before) = Allowed (1)"));
            assert!(details.contains(&format!("RequestAccessAsync = {}", describe(request))));
            assert!(details.ends_with(&format!("GetAccessStatus (after) = {}", describe(after))));
        }
    }

    #[test]
    #[ignore = "仅在普通 EXE 已获授权的桌面验证真实 WinRT 回执，不读取通知"]
    fn already_allowed_notification_access_on_host_ui() -> Result<(), crate::Error> {
        use std::{sync::mpsc, thread, time::Duration};
        let mut observer = None;
        crate::run(crate::Options::default(), |ui| {
            if UserNotificationListener::Current()?.GetAccessStatus()? != Status::Allowed {
                return Err(crate::Error::Check("测试进程未获授权，跳过系统请求"));
            }
            ui.send(island_core::stage::Input::Hidden(true))?;
            let (tx, rx) = mpsc::sync_channel(1);
            ui.request_notification_access(move |_| {
                let _ = tx.try_send(());
            })?;
            observer = Some(thread::spawn(move || {
                let reply = rx.recv_timeout(Duration::from_secs(5));
                ui.quit().unwrap();
                reply.unwrap();
                ui.notification_access()
            }));
            Ok(|_| {})
        })?;
        let NotificationAccess::Complete { details, .. } = observer.unwrap().join().unwrap() else {
            panic!("缺少系统授权回执");
        };
        println!("{details}");
        assert!(details.contains("RequestAccessAsync = Allowed (1)"));
        assert!(details.ends_with("GetAccessStatus (after) = Allowed (1)"));
        Ok(())
    }
}
