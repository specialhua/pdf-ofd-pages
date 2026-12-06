//! macOS Finder「打开方式」与拖入 Dock 图标事件接入。
//!
//! macOS 通过 LaunchServices 向应用发送 `kAEOpenDocuments`（`aevt` / `odoc`）Apple Event，
//! 而非将文件路径作为命令行参数传入。此处直接向 `NSAppleEventManager` 注册处理器，
//! 不覆盖 winit 内部的 `NSApplicationDelegate`。
//!
//! 注意：`[NSApp finishLaunching]` 会先安装 AppKit 默认 Apple Event 处理器（覆盖早先注册），
//! 再派发 `NSApplicationWillFinishLaunchingNotification`，随后才投递冷启动排队中的 `odoc` 事件。
//! 因此我们在立即注册的同时监听该通知并在通知回调中重新注册，确保冷启动与热切换均稳定生效。

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly};
use objc2_foundation::{
    MainThreadMarker, NSAppleEventDescriptor, NSAppleEventManager, NSNotification,
    NSNotificationCenter, NSObject, NSString,
};
use std::path::PathBuf;

// Apple Event FourCharCode 类型（AEEventClass / AEEventID / AEKeyword / DescType 均为 u32）
const K_CORE_EVENT_CLASS: u32 = u32::from_be_bytes(*b"aevt");
const K_AE_OPEN_DOCUMENTS: u32 = u32::from_be_bytes(*b"odoc");
const KEY_DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");
const TYPE_AE_LIST: u32 = u32::from_be_bytes(*b"list");
const TYPE_FILE_URL: u32 = u32::from_be_bytes(*b"furl");
const WILL_FINISH_LAUNCHING: &str = "NSApplicationWillFinishLaunchingNotification";

struct HandlerIvars {
    on_open: Box<dyn Fn(PathBuf)>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = HandlerIvars]
    struct OpenDocumentsHandler;

    impl OpenDocumentsHandler {
        #[unsafe(method(applicationWillFinishLaunching:))]
        fn application_will_finish_launching(&self, _notification: Option<&NSNotification>) {
            register_ae_handler(self);
        }

        #[unsafe(method(handleOpenDocuments:withReplyEvent:))]
        fn handle_open_documents(
            &self,
            event: Option<&NSAppleEventDescriptor>,
            _reply: Option<&NSAppleEventDescriptor>,
        ) {
            if let Some(path) = event.and_then(extract_file_path) {
                (self.ivars().on_open)(path);
            }
        }
    }
);

impl OpenDocumentsHandler {
    fn new(mtm: MainThreadMarker, on_open: impl Fn(PathBuf) + 'static) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(HandlerIvars {
            on_open: Box::new(on_open),
        });
        unsafe { msg_send![super(this), init] }
    }
}

fn register_ae_handler(handler: &OpenDocumentsHandler) {
    unsafe {
        let manager = NSAppleEventManager::sharedAppleEventManager();
        let target: &AnyObject = handler.as_ref();
        let _: () = msg_send![
            &*manager,
            setEventHandler: target,
            andSelector: sel!(handleOpenDocuments:withReplyEvent:),
            forEventClass: K_CORE_EVENT_CLASS,
            andEventID: K_AE_OPEN_DOCUMENTS
        ];
    }
}

/// 持有 Apple Event 处理器与通知观察者生命周期，随主事件循环退出自动注销。
pub struct OpenEventGuard {
    handler: Retained<OpenDocumentsHandler>,
}

impl Drop for OpenEventGuard {
    fn drop(&mut self) {
        unsafe {
            let center = NSNotificationCenter::defaultCenter();
            center.removeObserver(&self.handler);
            let manager = NSAppleEventManager::sharedAppleEventManager();
            let _: () = msg_send![
                &*manager,
                removeEventHandlerForEventClass: K_CORE_EVENT_CLASS,
                andEventID: K_AE_OPEN_DOCUMENTS
            ];
        }
    }
}

/// 在主线程注册 `kAEOpenDocuments` 处理器，收到文件时调用 `on_open`。
pub fn install(on_open: impl Fn(PathBuf) + 'static) -> Option<OpenEventGuard> {
    let mtm = MainThreadMarker::new()?;
    let handler = OpenDocumentsHandler::new(mtm, on_open);
    register_ae_handler(&handler);
    unsafe {
        let center = NSNotificationCenter::defaultCenter();
        let name = NSString::from_str(WILL_FINISH_LAUNCHING);
        center.addObserver_selector_name_object(
            &handler,
            sel!(applicationWillFinishLaunching:),
            Some(&name),
            None,
        );
    }
    Some(OpenEventGuard { handler })
}

fn extract_file_path(event: &NSAppleEventDescriptor) -> Option<PathBuf> {
    let direct: Option<Retained<NSAppleEventDescriptor>> =
        unsafe { msg_send![event, paramDescriptorForKeyword: KEY_DIRECT_OBJECT] };
    let direct = direct?;
    let desc_type: u32 = unsafe { msg_send![&*direct, descriptorType] };
    let mut paths = Vec::new();
    if desc_type == TYPE_AE_LIST {
        let count = direct.numberOfItems();
        // Apple Event list 下标从 1 开始
        for index in 1..=count {
            if let Some(item) = direct.descriptorAtIndex(index) {
                if let Some(path) = descriptor_to_path(&item) {
                    paths.push(path);
                }
            }
        }
    } else if let Some(path) = descriptor_to_path(&direct) {
        paths.push(path);
    }
    pick_preferred_path(paths)
}

fn descriptor_to_path(descriptor: &NSAppleEventDescriptor) -> Option<PathBuf> {
    let url = descriptor.fileURLValue().or_else(|| {
        let coerced: Option<Retained<NSAppleEventDescriptor>> =
            unsafe { msg_send![descriptor, coerceToDescriptorType: TYPE_FILE_URL] };
        coerced?.fileURLValue()
    })?;
    if !url.isFileURL() {
        return None;
    }
    let path = url.path()?;
    Some(PathBuf::from(path.to_string()))
}

fn pick_preferred_path(paths: Vec<PathBuf>) -> Option<PathBuf> {
    let mut first = None;
    for path in paths {
        if path.is_file() {
            return Some(path);
        }
        if first.is_none() {
            first = Some(path);
        }
    }
    first
}

#[cfg(test)]
mod tests {
    use super::{
        extract_file_path, pick_preferred_path, KEY_DIRECT_OBJECT, K_AE_OPEN_DOCUMENTS,
        K_CORE_EVENT_CLASS,
    };
    use objc2::rc::Retained;
    use objc2::{class, msg_send};
    use objc2_foundation::{NSAppleEventDescriptor, NSString, NSURL};
    use std::path::PathBuf;

    fn make_open_event(direct: &NSAppleEventDescriptor) -> Retained<NSAppleEventDescriptor> {
        unsafe {
            let event: Retained<NSAppleEventDescriptor> = msg_send![
                class!(NSAppleEventDescriptor),
                appleEventWithEventClass: K_CORE_EVENT_CLASS,
                eventID: K_AE_OPEN_DOCUMENTS,
                targetDescriptor: Option::<&NSAppleEventDescriptor>::None,
                returnID: 0i16,
                transactionID: 0i32
            ];
            let _: () = msg_send![
                &*event,
                setParamDescriptor: direct,
                forKeyword: KEY_DIRECT_OBJECT
            ];
            event
        }
    }

    #[test]
    fn extracts_file_path_from_single_and_list_open_documents_events() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("中文 示例.ofd");
        std::fs::write(&file, b"demo").unwrap();

        let ns_path = NSString::from_str(file.to_str().unwrap());
        let url = NSURL::fileURLWithPath(&ns_path);
        let item = NSAppleEventDescriptor::descriptorWithFileURL(&url);

        // 单文件事件
        let single_event = make_open_event(&item);
        assert_eq!(extract_file_path(&single_event), Some(file.clone()));

        // 多项列表事件（先放目录再放文件，应优先选文件）
        let dir_ns_path = NSString::from_str(dir.path().to_str().unwrap());
        let dir_url = NSURL::fileURLWithPath(&dir_ns_path);
        let dir_item = NSAppleEventDescriptor::descriptorWithFileURL(&dir_url);
        let list = NSAppleEventDescriptor::listDescriptor();
        list.insertDescriptor_atIndex(&dir_item, 1);
        list.insertDescriptor_atIndex(&item, 2);
        let list_event = make_open_event(&list);
        assert_eq!(extract_file_path(&list_event), Some(file));
    }

    #[test]
    fn prefers_existing_regular_file_over_directory() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("demo.pdf");
        std::fs::write(&file, b"%PDF-1.4").unwrap();
        let picked = pick_preferred_path(vec![dir.path().to_path_buf(), file.clone()]);
        assert_eq!(picked, Some(file));
    }

    #[test]
    fn falls_back_to_first_entry_when_none_is_regular_file() {
        let missing = PathBuf::from("/nonexistent/demo.ofd");
        assert_eq!(
            pick_preferred_path(vec![missing.clone()]),
            Some(missing)
        );
        assert_eq!(pick_preferred_path(Vec::new()), None);
    }
}
