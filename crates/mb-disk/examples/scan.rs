//! Print what MagpieBox sees: `cargo run -p mb-disk --example scan`.
//! Read-only; useful for hardware compatibility reports.

fn main() {
    let devices = mb_disk::device::scan(&mb_disk::device::Roots::default());
    match serde_json::to_string_pretty(&devices) {
        Ok(s) => eprintln!("{s}"),
        Err(e) => eprintln!("error: {e}"),
    }
}
