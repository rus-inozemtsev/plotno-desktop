//! Global shortcuts of an app, which the user can change.
//!
//! @see https://v2.tauri.app/plugin/global-shortcut/
//! @see https://docs.rs/tauri-plugin-global-shortcut/latest/tauri_plugin_global_shortcut/struct.GlobalShortcut.html
//! @see https://docs.rs/tauri/latest/tauri/path/struct.PathResolver.html#method.app_config_dir

use std::{
    collections::BTreeMap,
    fmt, fs, io,
    path::Path,
    process,
    sync::{Mutex, MutexGuard, PoisonError, TryLockError},
};

use serde_json::{Map, Value};
use tauri::{AppHandle, Manager};
use tauri_plugin_global_shortcut::{
    Builder, Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState,
};

/// Smallest number of modifier keys in a shortcut.
const MIN_MODIFIERS: usize = 2;

/// Extension that is added to the name of a damaged file.
const DAMAGED_EXTENSION: &str = "damaged";

/// Modifier keys of the default shortcuts.
const BASE_MODIFIERS: Modifiers = Modifiers::CONTROL
    .union(Modifiers::ALT)
    .union(Modifiers::SUPER);

/// Modifier keys with their symbols, in the order of the macOS menus.
const SYMBOLS: [(Modifiers, char); 4] = [
    (Modifiers::CONTROL, '⌃'),
    (Modifiers::ALT, '⌥'),
    (Modifiers::SHIFT, '⇧'),
    (Modifiers::SUPER, '⌘'),
];

/// Text forms of the shortcuts by the ids of their actions.
pub type Texts = BTreeMap<String, String>;

/// Action with a global shortcut.
pub struct Action {
    /// Id of the action. It is also the key in the file with the shortcuts.
    pub id: &'static str,
    /// Shortcut until the user changes it: the code of a key that is used with Control, Option and
    /// Command, for example `KeyL`, or a whole shortcut, for example `shift+super+Digit8`.
    pub key: &'static str,
    /// Runs the action on the main thread.
    pub run: fn(&AppHandle),
}

/// Place where the shortcuts are kept between launches.
pub enum Storage {
    /// Name of a JSON file in the folder with the settings of the app. Its other fields are kept.
    File(&'static str),
    /// Functions of an app that keeps the shortcuts together with its other settings.
    Custom {
        load: fn(&AppHandle) -> Texts,
        store: fn(&AppHandle, &Texts) -> Result<(), String>,
    },
}

/// Settings of the global shortcuts in an app.
pub struct Options {
    pub actions: &'static [Action],
    pub storage: Storage,
    /// Whether a shortcut can contain the space bar.
    pub is_space_allowed: bool,
    /// Whether a shortcut has to contain Control or Option.
    pub is_control_or_option_required: bool,
}

/// Reason why the shortcuts were not started or changed.
#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    /// The shortcut has too few modifier keys or an unsuitable key.
    NotAllowed,
    /// Another app uses the shortcut.
    Taken,
    /// Another action of this app uses the shortcut.
    UsedByAction,
    /// Any other failure, with its description for the log.
    Failed(String),
}

impl Error {
    /// Wraps an unexpected error.
    fn other(error: impl fmt::Display) -> Self {
        Self::Failed(error.to_string())
    }
}

impl fmt::Display for Error {
    /// Writes the description for the log.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotAllowed => "the shortcut is not allowed",
            Self::Taken => "another app uses the shortcut",
            Self::UsedByAction => "another action uses the shortcut",
            Self::Failed(details) => details,
        })
    }
}

impl std::error::Error for Error {}

/// Shortcuts by the ids of their actions.
type Shortcuts = BTreeMap<&'static str, Shortcut>;

/// Data of the running app.
struct Current {
    options: &'static Options,
    /// Current shortcuts. The lock is not held during a call of the system.
    shortcuts: Mutex<Shortcuts>,
    /// Lock that lets only one change run.
    change: Mutex<()>,
}

impl Current {
    /// Returns the current shortcuts.
    fn shortcuts(&self) -> MutexGuard<'_, Shortcuts> {
        self.shortcuts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// Returns the name of a key for the user, or nothing if the key is not suitable.
fn key_label(key: Code) -> Option<String> {
    if key == Code::Space {
        return Some("Space".into());
    }
    let name = key.to_string();
    name.strip_prefix("Key")
        .or_else(|| name.strip_prefix("Digit"))
        .map(Into::into)
}

/// Returns the symbols of the modifier keys of a shortcut.
fn symbols(shortcut: Shortcut) -> impl Iterator<Item = char> {
    SYMBOLS
        .into_iter()
        .filter(move |(modifier, _)| shortcut.mods.contains(*modifier))
        .map(|(_, symbol)| symbol)
}

/// Returns the symbols of a shortcut.
fn to_label(shortcut: Shortcut) -> String {
    let key = key_label(shortcut.key).unwrap_or_default();
    symbols(shortcut).chain(key.chars()).collect()
}

/// Returns the text forms of the shortcuts.
fn to_texts(shortcuts: &Shortcuts) -> Texts {
    shortcuts
        .iter()
        .map(|(id, shortcut)| ((*id).into(), shortcut.to_string()))
        .collect()
}

impl Action {
    /// Returns the shortcut that the action has until the user changes it.
    ///
    /// - reads a text with modifier keys as a whole shortcut
    /// - adds the default modifier keys to the code of a key
    fn default_shortcut(&self) -> Result<Shortcut, Error> {
        let shortcut = if self.key.contains('+') {
            self.key.parse().ok()
        } else {
            self.key
                .parse()
                .ok()
                .map(|key: Code| Shortcut::new(Some(BASE_MODIFIERS), key))
        };
        shortcut.ok_or_else(|| Error::Failed(format!("unknown key {}", self.key)))
    }
}

impl Options {
    /// Reads a shortcut from its text form, or returns nothing if the shortcut is not allowed.
    fn parse(&self, text: &str) -> Option<Shortcut> {
        let shortcut: Shortcut = text.parse().ok()?;
        let is_allowed = symbols(shortcut).count() >= MIN_MODIFIERS
            && key_label(shortcut.key).is_some()
            && (self.is_space_allowed || shortcut.key != Code::Space)
            && (!self.is_control_or_option_required
                || shortcut
                    .mods
                    .intersects(Modifiers::CONTROL | Modifiers::ALT));
        is_allowed.then_some(shortcut)
    }

    /// Selects different shortcuts for the actions.
    ///
    /// - takes the saved shortcuts that are allowed
    /// - uses the default ones for the other actions
    /// - leaves an action without a shortcut if another action uses its default one
    fn select(&self, saved: &Texts) -> Result<Shortcuts, Error> {
        let mut shortcuts = Shortcuts::new();
        for action in self.actions {
            if let Some(shortcut) = saved.get(action.id).and_then(|text| self.parse(text)) {
                add_unused(&mut shortcuts, action.id, shortcut);
            }
        }
        for action in self.actions {
            let shortcut = action.default_shortcut()?;
            if !shortcuts.contains_key(action.id) {
                add_unused(&mut shortcuts, action.id, shortcut);
            }
        }
        Ok(shortcuts)
    }
}

/// Adds the shortcut of an action unless another action uses it.
fn add_unused(shortcuts: &mut Shortcuts, id: &'static str, shortcut: Shortcut) {
    if !shortcuts.values().any(|used| *used == shortcut) {
        shortcuts.insert(id, shortcut);
    }
}

/// Reads the object in a JSON file, or returns an empty one if there is no file.
fn read_object(path: &Path) -> io::Result<Map<String, Value>> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Map::new()),
        Err(error) => Err(error),
    }
}

/// Reads the shortcuts from a JSON file.
fn read_file(path: &Path) -> io::Result<Texts> {
    let object = read_object(path)?;
    Ok(object
        .into_iter()
        .filter_map(|(id, value)| Some((id, value.as_str()?.to_owned())))
        .collect())
}

/// Tells whether a file was read but does not contain a JSON object.
fn is_damaged(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
    )
}

/// Writes the shortcuts to a JSON file.
///
/// - keeps the other fields of the file
/// - renames a damaged file and starts a new one
/// - writes a temporary file and gives it the final name
fn write_file(path: &Path, texts: &Texts) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let mut object = match read_object(path) {
        Err(error) if is_damaged(&error) => {
            fs::rename(path, path.with_added_extension(DAMAGED_EXTENSION))?;
            Map::new()
        }
        result => result?,
    };
    object.extend(
        texts
            .iter()
            .map(|(id, text)| (id.clone(), Value::from(text.as_str()))),
    );
    let temporary = path.with_added_extension(process::id().to_string());
    let result = fs::write(&temporary, serde_json::to_vec_pretty(&object)?)
        .and_then(|_| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Reads the saved shortcuts.
fn load(app: &AppHandle, storage: &Storage) -> Texts {
    match storage {
        Storage::File(name) => app
            .path()
            .app_config_dir()
            .map_err(Error::other)
            .and_then(|folder| read_file(&folder.join(name)).map_err(Error::other))
            .unwrap_or_else(|error| {
                eprintln!("Failed to read the shortcuts: {error}");
                Texts::new()
            }),
        Storage::Custom { load, .. } => load(app),
    }
}

/// Saves the shortcuts.
fn store(app: &AppHandle, storage: &Storage, texts: &Texts) -> Result<(), Error> {
    match storage {
        Storage::File(name) => {
            let folder = app.path().app_config_dir().map_err(Error::other)?;
            write_file(&folder.join(name), texts).map_err(Error::other)
        }
        Storage::Custom { store, .. } => store(app, texts).map_err(Error::Failed),
    }
}

/// Binds a shortcut to an action.
fn register(
    app: &AppHandle,
    run: fn(&AppHandle),
    shortcut: Shortcut,
) -> Result<(), tauri_plugin_global_shortcut::Error> {
    app.global_shortcut()
        .on_shortcut(shortcut, move |app, _shortcut, event| {
            if event.state() == ShortcutState::Pressed {
                run(app);
            }
        })
}

/// Releases a shortcut if the app has it, and logs a failure.
fn release(app: &AppHandle, shortcut: Shortcut) {
    let shortcuts = app.global_shortcut();
    if shortcuts.is_registered(shortcut)
        && let Err(error) = shortcuts.unregister(shortcut)
    {
        eprintln!("Failed to release the shortcut {shortcut}: {error}");
    }
}

/// Starts the global shortcuts. Call it once in the setup of the app.
///
/// - adds the plugin of Tauri for global shortcuts
/// - registers the saved shortcuts and the default ones for the other actions
/// - logs a warning for each shortcut that is not available
pub fn start(app: &AppHandle, options: &'static Options) -> Result<(), Error> {
    app.plugin(Builder::new().build()).map_err(Error::other)?;
    let shortcuts = options.select(&load(app, &options.storage))?;
    for action in options.actions {
        if let Some(shortcut) = shortcuts.get(action.id).copied()
            && let Err(error) = register(app, action.run, shortcut)
        {
            eprintln!("Global shortcut {shortcut} is not available: {error}");
        }
    }
    app.manage(Current {
        options,
        shortcuts: Mutex::new(shortcuts),
        change: Mutex::default(),
    });
    Ok(())
}

/// Returns the current shortcut of an action.
fn current(app: &AppHandle, id: &str) -> Option<Shortcut> {
    app.state::<Current>().shortcuts().get(id).copied()
}

/// Returns the text forms of all current shortcuts.
pub fn texts(app: &AppHandle) -> Texts {
    to_texts(&app.state::<Current>().shortcuts())
}

/// Returns the text form of the current shortcut of an action, which the menus of Tauri accept.
pub fn accelerator(app: &AppHandle, id: &str) -> Option<String> {
    current(app, id).map(|shortcut| shortcut.to_string())
}

/// Returns the symbols of the current shortcut of an action.
pub fn label(app: &AppHandle, id: &str) -> Option<String> {
    current(app, id).map(to_label)
}

/// Tells whether the system has given the current shortcut of an action to the app.
pub fn is_registered(app: &AppHandle, id: &str) -> bool {
    current(app, id).is_some_and(|shortcut| app.global_shortcut().is_registered(shortcut))
}

/// Replaces the shortcut of an action.
///
/// - rejects a shortcut that is not allowed or is used by another action or by another app
/// - does nothing if the action already has the shortcut
/// - registers the new shortcut and saves it
/// - releases the new shortcut and keeps the previous one if the saving fails
/// - releases the previous shortcut
pub fn change(app: &AppHandle, id: &str, text: &str) -> Result<(), Error> {
    let state = app.state::<Current>();
    let next = state.options.parse(text).ok_or(Error::NotAllowed)?;
    let action = state
        .options
        .actions
        .iter()
        .find(|action| action.id == id)
        .ok_or_else(|| Error::Failed(format!("unknown action {id}")))?;
    let _guard = match state.change.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(error)) => error.into_inner(),
        Err(TryLockError::WouldBlock) => {
            return Err(Error::Failed("another change is running".into()));
        }
    };
    let mut shortcuts = state.shortcuts().clone();
    if shortcuts
        .iter()
        .any(|(other, shortcut)| *other != id && *shortcut == next)
    {
        return Err(Error::UsedByAction);
    }
    if shortcuts.get(id) == Some(&next) && app.global_shortcut().is_registered(next) {
        return Ok(());
    }
    release(app, next);
    register(app, action.run, next).map_err(|_| Error::Taken)?;
    let previous = shortcuts.insert(action.id, next);
    if let Err(error) = store(app, &state.options.storage, &to_texts(&shortcuts)) {
        release(app, next);
        return Err(error);
    }
    *state.shortcuts() = shortcuts;
    if let Some(previous) = previous
        && previous != next
    {
        release(app, previous);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Creates options with two actions.
    fn options(is_space_allowed: bool, is_control_or_option_required: bool) -> Options {
        const ACTIONS: &[Action] = &[
            Action {
                id: "shortcut",
                key: "KeyL",
                run: |_| {},
            },
            Action {
                id: "show",
                key: "Space",
                run: |_| {},
            },
        ];
        Options {
            actions: ACTIONS,
            storage: Storage::File("settings.json"),
            is_space_allowed,
            is_control_or_option_required,
        }
    }

    #[test]
    fn allows_only_safe_shortcuts() {
        let options = options(false, false);
        let label = |text| options.parse(text).map(to_label);
        assert_eq!(label("Shift+Super+Digit5").as_deref(), Some("⇧⌘5"));
        assert_eq!(label("control+alt+super+KeyL").as_deref(), Some("⌃⌥⌘L"));
        for text in [
            "Super+KeyC",
            "Control+Alt+Escape",
            "Control+Alt",
            "Control+Alt+Space",
            "",
        ] {
            assert_eq!(label(text), None, "{text}");
        }
    }

    #[test]
    fn follows_the_rules_of_the_app() {
        let options = options(true, true);
        let label = |text| options.parse(text).map(to_label);
        assert_eq!(label("Control+Alt+Space").as_deref(), Some("⌃⌥Space"));
        assert_eq!(label("Alt+Super+Digit5").as_deref(), Some("⌥⌘5"));
        assert_eq!(label("Shift+Super+KeyL"), None);
    }

    #[test]
    fn selects_saved_and_default_shortcuts() {
        let options = options(true, false);
        let saved = Texts::from([
            ("shortcut".into(), "shift+super+KeyK".into()),
            ("show".into(), "super+KeyC".into()),
            ("other".into(), "text".into()),
        ]);
        let shortcuts = options.select(&saved).unwrap();
        assert_eq!(to_label(shortcuts["shortcut"]), "⇧⌘K");
        assert_eq!(to_label(shortcuts["show"]), "⌃⌥⌘Space");
        assert_eq!(shortcuts.len(), 2);
        assert_eq!(options.select(&to_texts(&shortcuts)).unwrap(), shortcuts);
    }

    #[test]
    fn reads_default_shortcuts() {
        let label = |key| {
            let action = Action {
                id: "shortcut",
                key,
                run: |_| {},
            };
            action.default_shortcut().map(to_label)
        };
        assert_eq!(label("KeyL").unwrap(), "⌃⌥⌘L");
        assert_eq!(label("shift+super+Digit8").unwrap(), "⇧⌘8");
        for key in ["L+", "shift+super", "Unknown"] {
            assert!(label(key).is_err(), "{key}");
        }
    }

    #[test]
    fn keeps_the_other_fields_of_the_file() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("app/settings.json");
        assert_eq!(read_file(&path).unwrap(), Texts::new());
        let texts = Texts::from([("shortcut".into(), "alt+super+KeyL".into())]);
        write_file(&path, &texts).unwrap();
        assert_eq!(read_file(&path).unwrap(), texts);

        fs::write(&path, r#"{"shortcut":null,"count":1,"folder":"a"}"#).unwrap();
        write_file(&path, &texts).unwrap();
        let object = read_object(&path).unwrap();
        assert_eq!(object["shortcut"], "alt+super+KeyL");
        assert_eq!(object["count"], 1);
        assert_eq!(object["folder"], "a");
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn keeps_a_copy_of_a_damaged_file() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("settings.json");
        let texts = Texts::from([("shortcut".into(), "alt+super+KeyL".into())]);
        for damaged in ["{\"folder\":", "[]", ""] {
            fs::write(&path, damaged).unwrap();
            assert!(read_file(&path).is_err());
            write_file(&path, &texts).unwrap();
            assert_eq!(read_file(&path).unwrap(), texts);
            let copy = folder.path().join("settings.json.damaged");
            assert_eq!(fs::read_to_string(copy).unwrap(), damaged);
        }
    }

    #[test]
    fn gives_a_shortcut_to_one_action() {
        let options = options(true, false);
        let saved = Texts::from([("shortcut".into(), "control+alt+super+Space".into())]);
        let shortcuts = options.select(&saved).unwrap();
        assert_eq!(to_label(shortcuts["shortcut"]), "⌃⌥⌘Space");
        assert!(!shortcuts.contains_key("show"));
        let saved = Texts::from([
            ("shortcut".into(), "alt+super+KeyM".into()),
            ("show".into(), "alt+super+KeyM".into()),
        ]);
        let shortcuts = options.select(&saved).unwrap();
        assert_eq!(to_label(shortcuts["show"]), "⌃⌥⌘Space");
    }
}
