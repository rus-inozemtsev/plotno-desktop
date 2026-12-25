# plotno-desktop

Shared code of the plotno desktop apps: Dreva, Kolas, Skarb, Sontsa, Vada and Znichka. It is a Rust library for [Tauri](https://v2.tauri.app). The updates are in a separate library, [plotno-updater](https://github.com/rus-inozemtsev/plotno-updater).

| Module      | What it does                                                                                     |
| ----------- | ------------------------------------------------------------------------------------------------ |
| `account`   | signs the user in through the browser, keeps the refresh token in the keychain, gives tokens     |
| `shortcuts` | registers the global shortcuts, changes them and keeps them between launches                     |
| `installer` | offers to move the app to Applications and the disk image to the Trash, on macOS only            |
| `http`      | creates the HTTP clients                                                                         |
| `error`     | describes the failures of the sign-in and of the requests                                        |

## Use

Add the library to `src-tauri/Cargo.toml`:

```toml
plotno-desktop = { git = "https://github.com/rus-inozemtsev/plotno-desktop", tag = "v0.2.0" }
```

### Sign-in

```rust
static ACCOUNT: Account = Account::new(Options {
    app: "Kolas",
    is_dark: false,
    auth_url: AUTH_URL,
    client_id: "kolas-desktop",
    resource: KOLAS_URL,
    keychain_service: "by.plotno.kolas",
});

ACCOUNT.sign_in(language, open_url)?;
let token = ACCOUNT.access_token()?;
```

- All functions block the thread. Call them outside the main thread.
- `keychain_service` and `client_id` name the keychain item. Do not change them in a released app: its users would have to sign in again.
- The library deletes the refresh token only at the sign-out and when the auth service answers `invalid_grant`. After any other failure the user stays signed in.
- `Error::SignedOut` tells the app to delete its own data about the user, such as the name and the email.
- After an answer 401 of the service pass the rejected token to `expire_access_token` and repeat the request once.
- An app that already has an access token passes it to `account::parse_user_id` and `request_profile_with`.
- `request_profile` returns the address of the avatar in `picture`. Without an avatar there is no such field. The address changes with every new avatar. Pass it to `request_avatar`, which returns nothing if the avatar was replaced or removed in the meantime. Keep the WebP picture next to the name and the email, and show the initials if there is no picture.
- If the keychain does not accept a new refresh token, the library keeps it in memory and saves it later.

The released apps use these names:

| App     | `keychain_service`                                                         | `client_id`      |
| ------- | -------------------------------------------------------------------------- | ---------------- |
| Dreva   | `by.plotno.dreva`                                                          | `dreva-desktop`  |
| Kolas   | `by.plotno.kolas`                                                          | `kolas-desktop`  |
| Skarb   | `by.plotno.skarb`, in tests `by.plotno.skarb.test`                         | `skarb-desktop`  |
| Sontsa  | `dev.sontsa.desktop`, in a development build `dev.sontsa.desktop.dev`      | `sontsa-desktop` |
| Vada    | `by.plotno.vada`                                                           | `vada-desktop`   |

### Global shortcuts

```rust
static SHORTCUTS: Options = Options {
    actions: &[Action { id: "shortcut", key: "KeyK", run: window::start_task }],
    storage: Storage::File("settings.json"),
    is_space_allowed: false,
    is_control_or_option_required: false,
};

shortcuts::start(app, &SHORTCUTS)?;
```

- Do not add `tauri-plugin-global-shortcut`: the library adds it.
- The default shortcut is `⌃⌥⌘` with the key of the action. For other modifier keys write the whole shortcut in `key`, for example `shift+super+Digit8`.
- The file is a JSON object with the ids of the actions as its keys. Do not change the ids and the name of the file in a released app.
- An app that keeps other settings in the same file and changes them itself uses `Storage::Custom`.
- After `change` update the menu of the app.
- An action has no shortcut if another action uses its default one at the start of the app. The user can choose another one.

The released apps use these settings:

| App     | Storage                           | Actions and keys                                               | Rules                           |
| ------- | --------------------------------- | -------------------------------------------------------------- | ------------------------------- |
| Dreva   | `Custom`, field of `settings.json` | `shortcut` KeyN                                               |                                 |
| Kolas   | `settings.json`                   | `shortcut` KeyK                                                |                                 |
| Skarb   | `settings.json`                   | `shortcut` KeyP                                                | `is_control_or_option_required` |
| Sontsa  | `shortcuts.json`                  | `show` Space, `area` Digit8, `window` Digit9, `screen` Digit0  | `is_space_allowed`              |
| Vada    | `settings.json`                   | `shortcut` KeyL                                                |                                 |
| Znichka | `settings.json`                   | `shortcut` KeyZ                                                |                                 |

### Installation

1. Create the windows at the end of the setup, not in `tauri.conf.json`: set `create` to `false` there or leave the list of windows empty. Tauri creates the windows of the configuration before the setup, so they would appear under the question.
2. At the start of the setup, before the app opens its files: if `installer::move_to_applications(app, language)` returns true, exit the process.
3. Then call `shortcuts::start`, and create the windows last.
4. After the window is shown, but not at the launch at login: `installer::offer_removal(app, language)`.
5. Add `NSDownloadsFolderUsageDescription` to `Info.plist`.

If the app stays in its place after the first question, it then receives the files that the system opened during the question. If the app is moved, the new copy does not receive them. During the second question it works as usual.

## Languages

The texts are in Belarusian, English and Russian. The codes are `be`, `en` and `ru`, and any other code gives English.

## Development

- `bun install`
- `bun run check`
- `cargo test`

The tests create items with unique names in the login keychain and delete them. The test of the shortcuts runs an app without windows and occupies `⌃⌥⌘U` and `⌃⌥⇧⌘` with `G`, `H`, `J` and `Y` for a moment.

## Release

1. Change the version in `Cargo.toml`.
2. Commit, create the tag `v<version>` and push both.
3. Change the tag in `Cargo.toml` of each app and release the app.

## License

[PolyForm Strict 1.0.0](LICENSE) with [additional permissions](ADDITIONAL-PERMISSIONS.md).
