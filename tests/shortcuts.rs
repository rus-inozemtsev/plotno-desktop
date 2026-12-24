//! Checks the global shortcuts in a running app without windows.
//!
//! @see https://docs.rs/tauri/latest/tauri/test/index.html
//! @see https://doc.rust-lang.org/cargo/reference/cargo-targets.html#the-harness-field

use std::{fs, process, thread};

use plotno_desktop::shortcuts::{self, Action, Error, Options, Storage};
use tauri::{AppHandle, Manager, RunEvent, Wry, test};
use tauri_plugin_global_shortcut::GlobalShortcutExt;

/// Name of the file with the shortcuts.
const FILE_NAME: &str = "settings.json";

/// Settings of the shortcuts in the app of the test.
static OPTIONS: Options = Options {
    actions: &[
        Action {
            id: "shortcut",
            key: "KeyY",
            run: |_| {},
        },
        Action {
            id: "other",
            key: "KeyU",
            run: |_| {},
        },
    ],
    storage: Storage::File(FILE_NAME),
    is_space_allowed: false,
    is_control_or_option_required: false,
};

/// Changes the shortcuts and compares them with the file.
fn check(app: &AppHandle) {
    let is_occupied = |text: &str| app.global_shortcut().is_registered(text);
    let label = || shortcuts::label(app, "shortcut").unwrap();
    let path = app.path().app_config_dir().unwrap().join(FILE_NAME);
    assert_eq!(label(), "⌃⌥⇧⌘Y", "the saved shortcut is used");
    assert!(shortcuts::is_registered(app, "shortcut"));

    let next = "control+alt+shift+super+KeyJ";
    shortcuts::change(app, "shortcut", next).unwrap();
    assert_eq!(label(), "⌃⌥⇧⌘J");
    assert!(!is_occupied("control+alt+shift+super+KeyY"));
    assert!(shortcuts::is_registered(app, "shortcut"));
    shortcuts::change(app, "shortcut", next).unwrap();

    assert_eq!(
        shortcuts::change(app, "shortcut", "super+KeyC"),
        Err(Error::NotAllowed)
    );
    assert_eq!(
        shortcuts::change(app, "other", next),
        Err(Error::UsedByAction)
    );

    let saved = fs::read_to_string(&path).unwrap();
    assert!(saved.contains("KeyJ") && saved.contains("\"kept\""));

    let leftover = "control+alt+shift+super+KeyG";
    app.global_shortcut().register(leftover).unwrap();
    shortcuts::change(app, "shortcut", leftover).unwrap();
    assert_eq!(label(), "⌃⌥⇧⌘G");
    shortcuts::change(app, "shortcut", next).unwrap();

    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    let result = shortcuts::change(app, "shortcut", "control+alt+shift+super+KeyH");
    assert!(matches!(result, Err(Error::Failed(_))));
    assert!(!is_occupied("control+alt+shift+super+KeyH"));
    assert_eq!(label(), "⌃⌥⇧⌘J", "a failed change keeps the shortcut");
    assert!(shortcuts::is_registered(app, "shortcut"));
}

fn main() {
    let mut context = test::mock_context::<Wry, _>(test::noop_assets());
    context.config_mut().identifier = format!("by.plotno.desktop.test.{}", process::id());
    let mut app = tauri::Builder::default().build(context).unwrap();
    #[cfg(target_os = "macos")]
    app.set_activation_policy(tauri::ActivationPolicy::Prohibited);
    app.run(|app, event| {
        if !matches!(event, RunEvent::Ready) {
            return;
        }
        let folder = app.path().app_config_dir().unwrap();
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            folder.join(FILE_NAME),
            r#"{"shortcut":"shift+control+alt+super+KeyY","kept":true}"#,
        )
        .unwrap();
        shortcuts::start(app, &OPTIONS).unwrap();
        let app = app.clone();
        thread::spawn(move || {
            let checked = app.clone();
            let is_passed = thread::spawn(move || check(&checked)).join().is_ok();
            fs::remove_dir_all(&folder).unwrap();
            process::exit(i32::from(!is_passed));
        });
    });
}
