# Rust on Windows, for beginners

Set-up and daily commands are in [DEVELOPMENT.md](DEVELOPMENT.md). This page explains the language and tools using this project.

## Words you will see

| Word | Meaning |
| --- | --- |
| `cargo` | Builds, tests and downloads libraries. |
| `rustup` | Installs and updates Rust. |
| crate | One package: a program or a library. |
| workspace | Several crates built together (this project). |
| `Cargo.toml` | Lists a crate's name and dependencies. |
| `Cargo.lock` | The exact versions used. Commit it. |
| `target/` | Build output. Safe to delete. |

## The work cycle

1. Edit the code.
2. `make check` shows errors quickly. Read the first one first; Rust's messages usually say how to fix it.
3. `make test`
4. `make run`
5. `make fmt`, then commit.

## The language in six ideas

**1. Variables do not change unless you say so.**

```rust
let name = "backup";     // fixed
let mut count = 0;       // can change
count += 1;
```

**2. Every value has one owner.** Passing it on moves it. `&` lends it instead.

```rust
fn show(text: &str) { println!("{text}"); }   // borrows

let name = String::from("photos");
show(&name);             // name is still usable here
```

The compiler checks this, which prevents crashes from using freed memory.

**3. Group data with `struct`, list choices with `enum`.**

```rust
struct Job { name: String, files: u64 }

enum Format { Zip, TarZst }

fn extension(format: Format) -> &'static str {
    match format {               // every choice must be handled
        Format::Zip => "zip",
        Format::TarZst => "tar.zst",
    }
}
```

**4. There is no null.** A value that may be missing is an `Option`: `Some(x)` or `None`.

```rust
if let Some(path) = latest_backup() {
    println!("{}", path.display());
}
```

**5. Errors are values.** A function that can fail returns `Result`. `?` passes the error to the caller.

```rust
fn total_size(paths: &[std::path::PathBuf]) -> std::io::Result<u64> {
    let mut total = 0;
    for path in paths {
        total += std::fs::metadata(path)?.len();
    }
    Ok(total)
}
```

**6. Slow work goes on another thread** and reports back through a channel.

```rust
let (sender, receiver) = std::sync::mpsc::channel();
std::thread::spawn(move || {
    sender.send("done").ok();
});
println!("{}", receiver.recv().unwrap());
```

## Your own window app

```powershell
cargo new hello
```

```powershell
cd hello
```

```powershell
cargo add eframe@0.31
```

Put this in `src/main.rs`, then `cargo run`:

```rust
use eframe::egui;

fn main() -> eframe::Result {
    let mut clicks = 0;
    eframe::run_simple_native("Hello", Default::default(), move |ctx, _| {
        egui::CentralPanel::default().show(ctx, |ui| {
            if ui.button("Click me").clicked() {
                clicks += 1;
            }
            ui.label(format!("Clicks: {clicks}"));
        });
    })
}
```

egui has no XAML or designer. The function redraws the window from your data each time. In this project the pages are the `page_*` functions in `crates/backitup-app/src/app.rs`, colours are in `theme.rs` and reusable controls in `widgets.rs`.

## Tests

Put small tests next to the code:

```rust
#[cfg(test)]
mod tests {
    #[test]
    fn adds() {
        assert_eq!(2 + 2, 4);
    }
}
```

## Main libraries used here

| Library | For |
| --- | --- |
| `eframe` / `egui` | Window |
| `clap` | Command line |
| `rusqlite` | SQLite |
| `serde` | Reading and writing JSON |
| `zip`, `tar`, `zstd` | Archives |
| `age` | Encryption |
| `reqwest` | Web requests |
| `windows` | Calling Windows directly |
| `tray-icon`, `notify-rust` | Tray and notifications |

Add one with `cargo add <name>`. Check its page on <https://crates.io> first: recent updates, many downloads and a suitable licence.

## Making a change here

Example: a new setting.

1. Add the field in `backitup-core`, with a default.
2. Use it in `backitup-service`.
3. Add a command-line option in `backitup-cli` and a control in `backitup-app`.
4. Add a test, then run `make test`.

## Learn more

- The Rust Book: <https://doc.rust-lang.org/book/>
- Rust by Example: <https://doc.rust-lang.org/rust-by-example/>
- egui demo: <https://www.egui.rs>
