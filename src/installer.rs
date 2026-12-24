//! Offers to finish the installation: to move the app to the "Applications" folder and the disk
//! image to the Trash.
//!
//! @see https://ss64.com/mac/hdiutil.html
//! @see https://ss64.com/mac/diskutil.html
//! @see https://ss64.com/mac/ditto.html
//! @see https://docs.rs/plist/latest/plist/fn.from_bytes.html
//! @see https://developer.apple.com/documentation/appkit/nsalert
//! @see https://developer.apple.com/documentation/appkit/nsapplication/delegate
//! @see https://developer.apple.com/documentation/corefoundation/cfrunloopperformblock(_:_:_:)
//! @see https://developer.apple.com/documentation/foundation/filemanager/trashitem(at:resultingitemurl:)

use std::{
    cell::{Cell, RefCell},
    env, fmt, fs,
    path::{Path, PathBuf},
    process::{self, Command},
    thread,
    time::Duration,
};

use block2::RcBlock;
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained,
    runtime::ProtocolObject, sel,
};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertSecondButtonReturn, NSApplication,
    NSApplicationActivationOptions, NSApplicationDelegate, NSEventModifierFlags,
    NSRunningApplication,
};
use objc2_core_foundation::{CFRunLoop, kCFRunLoopDefaultMode};
use objc2_foundation::{NSArray, NSFileManager, NSObject, NSObjectProtocol, NSString, NSURL};
use serde::Deserialize;
use tauri::{AppHandle, Manager};

/// Name of the file that is created when the user keeps the disk image.
const KEPT_FILE: &str = "installer-kept";

/// Name of the link to the "Applications" folder in the disk image.
const APPLICATIONS_LINK: &str = "Applications";

/// Part of the path from which macOS runs a downloaded app that was not moved.
const TRANSLOCATION: &str = "/AppTranslocation/";

/// Number of attempts to eject the disk image.
const EJECT_ATTEMPTS: usize = 10;

/// Pause between the attempts to eject the disk image.
const EJECT_PAUSE: Duration = Duration::from_millis(500);

/// Texts of the module in one language. `{}` stands for the name of the app.
struct Texts {
    move_title: &'static str,
    move_text: &'static str,
    move_button: &'static str,
    move_failed: &'static str,
    trash_title: &'static str,
    trash_text: &'static str,
    trash_button: &'static str,
    trash_failed: &'static str,
    not_now: &'static str,
    keep: &'static str,
    close: &'static str,
}

const EN: Texts = Texts {
    move_title: "Move {} to Applications?",
    move_text: "{} is running from the disk image. It has to be in Applications to receive updates.",
    move_button: "Move",
    move_failed: "{} was not moved. Drag it to Applications yourself.",
    trash_title: "Move the installer to the Trash?",
    trash_text: "{} is installed. The disk image is no longer needed.",
    trash_button: "Move to Trash",
    trash_failed: "The installer was not moved. Eject the disk image and delete the file yourself.",
    not_now: "Not Now",
    keep: "Keep",
    close: "Close",
};

const BE: Texts = Texts {
    move_title: "Перанесці {} у «Праграмы»?",
    move_text: "{} працуе з вобраза дыска. Каб атрымліваць абнаўленні, праграма павінна быць у «Праграмах».",
    move_button: "Перанесці",
    move_failed: "Перанесці {} не атрымалася. Перацягніце праграму ў «Праграмы» самі.",
    trash_title: "Перанесці ўсталёўшчык у сметніцу?",
    trash_text: "{} ужо ўсталявана. Вобраз дыска больш не патрэбны.",
    trash_button: "У сметніцу",
    trash_failed: "Перанесці ўсталёўшчык не атрымалася. Выміце вобраз дыска і выдаліце файл самі.",
    not_now: "Не цяпер",
    keep: "Пакінуць",
    close: "Закрыць",
};

const RU: Texts = Texts {
    move_title: "Перенести {} в «Программы»?",
    move_text: "{} работает из образа диска. Чтобы получать обновления, приложение должно быть в «Программах».",
    move_button: "Перенести",
    move_failed: "Перенести {} не получилось. Перетащите приложение в «Программы» сами.",
    trash_title: "Перенести установщик в корзину?",
    trash_text: "{} уже в «Программах». Образ диска больше не нужен.",
    trash_button: "В корзину",
    trash_failed: "Перенести установщик не получилось. Извлеките образ диска и удалите файл сами.",
    not_now: "Не сейчас",
    keep: "Оставить",
    close: "Закрыть",
};

/// Returns the texts in a language.
fn texts(language: &str) -> &'static Texts {
    match language {
        "be" => &BE,
        "ru" => &RU,
        _ => &EN,
    }
}

/// Error with a description for the log.
#[derive(Debug)]
struct Failure(String);

impl Failure {
    fn new(error: impl fmt::Display) -> Self {
        Self(error.to_string())
    }
}

/// Answer of the system about the attached disk images.
#[derive(Deserialize)]
struct Attached {
    images: Vec<AttachedImage>,
}

/// Attached disk image.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct AttachedImage {
    image_path: Option<PathBuf>,
    #[serde(default)]
    system_entities: Vec<Entity>,
}

/// Part of a disk image.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Entity {
    mount_point: Option<PathBuf>,
}

/// Disk image from which the app was installed.
#[derive(Clone, Debug)]
struct Installer {
    file: PathBuf,
    volume: PathBuf,
    bundle: PathBuf,
}

/// Runs a system tool and returns its output.
fn run(tool: &str, arguments: &[&Path]) -> Result<Vec<u8>, Failure> {
    let output = Command::new(tool)
        .args(arguments)
        .output()
        .map_err(Failure::new)?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(Failure(format!(
            "{tool}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

/// Returns the path of the running app bundle.
fn current_bundle() -> Option<PathBuf> {
    let executable = env::current_exe().ok()?;
    let bundle = executable.ancestors().nth(3)?;
    (bundle.extension()? == "app").then(|| bundle.to_path_buf())
}

/// Returns the folders in which apps are installed.
fn application_folders() -> Vec<PathBuf> {
    let personal = env::home_dir().map(|home| home.join("Applications"));
    [Some(PathBuf::from("/Applications")), personal]
        .into_iter()
        .flatten()
        .collect()
}

/// Finds the running app in a volume.
///
/// - reads the visible items of the volume
/// - returns nothing if there is anything except one app and the link to the applications
/// - returns nothing if the executable differs from the executable of the running app
fn find_in_volume(volume: &Path) -> Option<PathBuf> {
    let executable = env::current_exe().ok()?;
    let mut items: Vec<PathBuf> = fs::read_dir(volume)
        .ok()?
        .filter_map(|item| Some(item.ok()?.path()))
        .filter(|path| {
            let name = path.file_name().unwrap_or_default();
            name != APPLICATIONS_LINK && !name.to_string_lossy().starts_with('.')
        })
        .collect();
    let bundle = items.pop().filter(|_| items.is_empty())?;
    let copy = bundle.join("Contents/MacOS").join(executable.file_name()?);
    let is_same = fs::metadata(&copy).ok()?.len() == fs::metadata(&executable).ok()?.len()
        && fs::read(&copy).ok()? == fs::read(&executable).ok()?;
    is_same.then_some(bundle)
}

/// Finds the attached disk image that contains the running version of the app.
fn find_installer() -> Result<Option<Installer>, Failure> {
    let answer = run("/usr/bin/hdiutil", &["info".as_ref(), "-plist".as_ref()])?;
    let attached: Attached = plist::from_bytes(&answer).map_err(Failure::new)?;
    Ok(attached.images.into_iter().find_map(|image| {
        let file = image
            .image_path
            .filter(|path| path.extension().is_some_and(|extension| extension == "dmg"))?;
        let mut volumes = image
            .system_entities
            .into_iter()
            .filter_map(|entity| entity.mount_point);
        let volume = volumes.next().filter(|_| volumes.next().is_none())?;
        let bundle = find_in_volume(&volume)?;
        Some(Installer {
            file,
            volume,
            bundle,
        })
    }))
}

/// Moves a file or a folder to the Trash.
fn trash(path: &Path) -> Result<(), Failure> {
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, None)
        .map_err(|error| Failure::new(error.localizedDescription()))
}

/// Ejects the disk image and moves its file to the Trash.
///
/// - repeats the ejection while the volume is in use
/// - leaves the file in its place if the volume is not ejected
fn remove(installer: &Installer) -> Result<(), Failure> {
    let mut attempt = 1;
    while let Err(error) = run(
        "/usr/sbin/diskutil",
        &["eject".as_ref(), installer.volume.as_ref()],
    ) {
        if attempt == EJECT_ATTEMPTS {
            return Err(error);
        }
        attempt += 1;
        thread::sleep(EJECT_PAUSE);
    }
    trash(&installer.file)
}

/// Copies the app to a folder.
///
/// - copies the app under a temporary name
/// - removes the mark of a downloaded file, because the user has already allowed the app to run
/// - moves the previous copy of the app to the Trash
/// - gives the new copy its final name and returns its path
fn install(bundle: &Path, folder: &Path) -> Result<PathBuf, Failure> {
    let name = bundle.file_name().unwrap_or_default();
    let target = folder.join(name);
    let draft = folder.join(format!(".{}-{}", name.to_string_lossy(), process::id()));
    let result = run("/usr/bin/ditto", &[bundle, &draft])
        .and_then(|_| {
            run(
                "/usr/bin/xattr",
                &[
                    "-dr".as_ref(),
                    "com.apple.quarantine".as_ref(),
                    draft.as_ref(),
                ],
            )
        })
        .and_then(|_| {
            if target.exists() {
                trash(&target)
            } else {
                Ok(())
            }
        })
        .and_then(|_| fs::rename(&draft, &target).map_err(Failure::new));
    if result.is_err() {
        let _ = fs::remove_dir_all(&draft);
    }
    result.map(|_| target)
}

define_class!(
    /// Delegate that replaces the delegate of the event loop during a question.
    ///
    /// - keeps the addresses that the system opens
    /// - ignores the other events
    // SAFETY: `NSObject` has no requirements for its subclasses, and the class has no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = RefCell<Vec<Retained<NSURL>>>]
    struct QuestionDelegate;

    // SAFETY: the protocol has no requirements.
    unsafe impl NSObjectProtocol for QuestionDelegate {}

    // SAFETY: the signature of the method is the same as in the protocol.
    unsafe impl NSApplicationDelegate for QuestionDelegate {
        #[unsafe(method(application:openURLs:))]
        fn open_urls(&self, _application: &NSApplication, urls: &NSArray<NSURL>) {
            self.ivars().borrow_mut().extend(urls.iter());
        }
    }
);

impl QuestionDelegate {
    /// Creates a delegate without addresses.
    fn new(thread: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(thread).set_ivars(RefCell::default());
        // SAFETY: `init` of `NSObject` has this signature.
        unsafe { msg_send![super(this), init] }
    }
}

/// Runs an action that shows a question during the setup.
///
/// - replaces the delegate of the event loop
/// - runs the action and returns the delegate
/// - passes the files that the system has opened to the delegate after the setup
fn with_question_delegate<T>(thread: MainThreadMarker, action: impl FnOnce() -> T) -> T {
    let application = NSApplication::sharedApplication(thread);
    let previous = application.delegate();
    let current = QuestionDelegate::new(thread);
    application.setDelegate(Some(ProtocolObject::from_ref(&*current)));
    let result = action();
    application.setDelegate(previous.as_deref());
    let urls = current.ivars().take();
    if !urls.is_empty() {
        run_on_main_loop(move || deliver(&urls));
    }
    result
}

/// Passes opened addresses to the delegate of the application.
fn deliver(urls: &[Retained<NSURL>]) {
    let Some(thread) = MainThreadMarker::new() else {
        return;
    };
    let application = NSApplication::sharedApplication(thread);
    if let Some(delegate) = application.delegate()
        && delegate.respondsToSelector(sel!(application:openURLs:))
    {
        delegate.application_openURLs(&application, &NSArray::from_retained_slice(urls));
    }
}

/// Runs an action on the main thread outside the handler of the event loop.
fn run_on_main_loop(action: impl FnOnce() + Send + 'static) {
    let Some(main) = CFRunLoop::main() else {
        return;
    };
    let action = Cell::new(Some(action));
    let block = RcBlock::new(move || {
        if let Some(action) = action.take() {
            action();
        }
    });
    // SAFETY: the mode is a string, and the action can be sent to the main thread.
    unsafe {
        main.perform_block(
            kCFRunLoopDefaultMode.map(|mode| mode.as_ref()),
            Some(&block),
        );
    }
    main.wake_up();
}

/// Shows a question and returns true if the user agrees.
///
/// - returns nothing if the question is closed without an answer
/// - puts the app in front of the other apps
/// - assigns Return to the refusal and Command-Return to the consent
fn ask(title: &str, text: &str, accept: &str, decline: &str) -> Option<bool> {
    let thread = MainThreadMarker::new()?;
    let alert = create_alert(thread, title, text);
    alert.addButtonWithTitle(&NSString::from_str(decline));
    let button = alert.addButtonWithTitle(&NSString::from_str(accept));
    button.setKeyEquivalent(&NSString::from_str("\r"));
    button.setKeyEquivalentModifierMask(NSEventModifierFlags::Command);
    let answer = alert.runModal();
    if answer == NSAlertSecondButtonReturn {
        Some(true)
    } else if answer == NSAlertFirstButtonReturn {
        Some(false)
    } else {
        None
    }
}

/// Shows a message with a button that closes it.
fn notify(title: &str, text: &str, close: &str) {
    if let Some(thread) = MainThreadMarker::new() {
        let alert = create_alert(thread, title, text);
        alert.addButtonWithTitle(&NSString::from_str(close));
        alert.runModal();
    }
}

/// Creates a message without buttons and puts the app in front of the other apps.
fn create_alert(thread: MainThreadMarker, title: &str, text: &str) -> Retained<NSAlert> {
    let alert = NSAlert::new(thread);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(text));
    #[allow(deprecated)]
    NSApplication::sharedApplication(thread).activateIgnoringOtherApps(true);
    alert
}

/// Returns the name of the app for the user.
fn app_name(app: &AppHandle) -> String {
    let info = app.package_info();
    app.config()
        .product_name
        .clone()
        .unwrap_or_else(|| info.name.clone())
}

/// Brings another running copy of the app to the front and returns true if there is one.
fn activate_other_copy(app: &AppHandle) -> bool {
    let identifier = NSString::from_str(&app.config().identifier);
    NSRunningApplication::runningApplicationsWithBundleIdentifier(&identifier)
        .iter()
        .find(|copy| copy.processIdentifier() != process::id() as i32)
        .is_some_and(|copy| {
            copy.activateWithOptions(NSApplicationActivationOptions::ActivateAllWindows)
        })
}

/// Offers to move the app to the "Applications" folder if it runs from its disk image.
///
/// Call it on the main thread in the setup, before the app creates its windows and opens its
/// files. If it returns true, the app has to exit, because another copy is running.
///
/// - returns false if the app does not run from a disk image or the user declines
/// - brings the installed copy to the front if it is already running
/// - otherwise copies the app and starts the copy
pub fn move_to_applications(app: &AppHandle, language: &str) -> bool {
    let (Some(bundle), Some(thread)) = (current_bundle(), MainThreadMarker::new()) else {
        return false;
    };
    let is_translocated = bundle.to_string_lossy().contains(TRANSLOCATION);
    if !is_translocated && !bundle.starts_with("/Volumes") {
        return false;
    }
    let installer = match find_installer() {
        Ok(Some(installer)) => installer,
        Ok(None) => return false,
        Err(error) => {
            eprintln!("Failed to find the disk image: {}", error.0);
            return false;
        }
    };
    if activate_other_copy(app) {
        return true;
    }
    let texts = texts(language);
    let fill = |text: &str| text.replace("{}", &app_name(app));
    let is_accepted = with_question_delegate(thread, || {
        ask(
            &fill(texts.move_title),
            &fill(texts.move_text),
            texts.move_button,
            texts.not_now,
        )
    });
    if is_accepted != Some(true) {
        return false;
    }
    let result = install(&installer.bundle, Path::new("/Applications"))
        .and_then(|target| run("/usr/bin/open", &["-n".as_ref(), target.as_ref()]));
    if let Err(error) = &result {
        eprintln!("Failed to move the app: {}", error.0);
        with_question_delegate(thread, || {
            notify(
                &fill(texts.move_title),
                &fill(texts.move_failed),
                texts.close,
            );
        });
    }
    result.is_ok()
}

/// Offers to move the disk image of the running version to the Trash.
///
/// Call it when the app is ready. It works in the background and does not ask again after a refusal.
///
/// - does nothing if the app is not in the "Applications" folder
/// - does nothing if no attached disk image contains the running version
/// - asks the user
/// - ejects the disk image and moves its file to the Trash
pub fn offer_removal(app: &AppHandle, language: &str) {
    let is_installed = current_bundle().is_some_and(|bundle| {
        application_folders()
            .iter()
            .any(|folder| bundle.starts_with(folder))
    });
    let Ok(kept) = app.path().app_data_dir().map(|dir| dir.join(KEPT_FILE)) else {
        return;
    };
    if !is_installed || kept.exists() {
        return;
    }
    let app = app.clone();
    let texts = texts(language);
    thread::spawn(move || {
        let installer = match find_installer() {
            Ok(Some(installer)) => installer,
            Ok(None) => return,
            Err(error) => {
                eprintln!("Failed to find the disk image: {}", error.0);
                return;
            }
        };
        let name = app_name(&app);
        run_on_main_loop(move || {
            let is_accepted = ask(
                texts.trash_title,
                &texts.trash_text.replace("{}", &name),
                texts.trash_button,
                texts.keep,
            );
            let Some(is_accepted) = is_accepted else {
                return;
            };
            if !is_accepted {
                let result = kept
                    .parent()
                    .map_or(Ok(()), fs::create_dir_all)
                    .and_then(|_| fs::write(&kept, []));
                if let Err(error) = result {
                    eprintln!("Failed to remember the answer: {error}");
                }
                return;
            }
            thread::spawn(move || {
                let Err(error) = remove(&installer) else {
                    return;
                };
                eprintln!("Failed to remove the disk image: {}", error.0);
                run_on_main_loop(|| {
                    notify(texts.trash_title, texts.trash_failed, texts.close);
                });
            });
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_only_the_running_app_in_a_volume() {
        let volume = tempfile::tempdir().unwrap();
        let executable = env::current_exe().unwrap();
        let bundle = volume.path().join("Test.app");
        let folder = bundle.join("Contents/MacOS");
        let copy = folder.join(executable.file_name().unwrap());
        fs::create_dir_all(&folder).unwrap();
        fs::write(volume.path().join(".DS_Store"), []).unwrap();
        fs::write(volume.path().join(APPLICATIONS_LINK), []).unwrap();
        assert_eq!(find_in_volume(volume.path()), None);
        fs::copy(&executable, &copy).unwrap();
        assert_eq!(find_in_volume(volume.path()), Some(bundle));
        fs::write(&copy, "another version").unwrap();
        assert_eq!(find_in_volume(volume.path()), None);
        fs::copy(&executable, &copy).unwrap();
        fs::write(volume.path().join("Other.txt"), []).unwrap();
        assert_eq!(find_in_volume(volume.path()), None);
    }

    #[test]
    fn reads_the_attached_images_of_the_system() {
        let answer = run("/usr/bin/hdiutil", &["info".as_ref(), "-plist".as_ref()]).unwrap();
        plist::from_bytes::<Attached>(&answer).unwrap();
    }

    #[test]
    #[ignore = "needs an attached disk image in INSTALLER_FILE and INSTALLER_VOLUME"]
    fn ejects_and_trashes_a_disk_image() {
        let installer = Installer {
            file: env::var_os("INSTALLER_FILE").unwrap().into(),
            volume: env::var_os("INSTALLER_VOLUME").unwrap().into(),
            bundle: PathBuf::new(),
        };
        remove(&installer).unwrap();
        assert!(!installer.file.exists());
        assert!(!installer.volume.exists());
    }
}
