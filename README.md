# SwiftSuite

Everyday Windows programs, rewritten in Rust to be small and fast. Each has a
folder of its own here and works without the others.

| App | In place of | State |
|---|---|---|
| [SwiftExplorer](SwiftExplorer) | File Explorer | 0.1: usable, still being tested |

SwiftDrive, a OneDrive sync program that SwiftExplorer already works with, is to
follow.

## Build

You need Windows 11, [Rust](https://rustup.rs) and the Visual Studio C++ build tools.

    cargo build --release -p swiftexplorer

The programs end up in `target\release`. Each app's README says how to use it.

## How it is arranged

- The top `Cargo.toml` joins the apps into one workspace, with the versions, build
  profiles and lint rules they share.
- Each app has its own version number, README and `docs` folder. Commit messages start
  with the app's name, and releases are tagged per app: `swiftexplorer-v0.1.0`.
- Code moves into a shared crate only once two apps really use it.

## Licence

[MIT](LICENSE). Not affiliated with or endorsed by Microsoft; its product names belong
to it.
