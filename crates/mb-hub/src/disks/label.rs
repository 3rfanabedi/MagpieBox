//! Printable disk label: a QR code on the left, the big name on the right.
//! The QR code is a plain-text note with the disk's details (see
//! [`qr_note`]): any phone camera shows it, no app needed. Pure SVG, no external fonts or scripts. Sizes are
//! chosen at print time (owner, 2026-10-31): label-printer rolls one per
//! page, or an A4 sheet of labels with every disk.

use qrcode::{EcLevel, QrCode, types::Color};

use super::catalog::Disk;

/// A label size, in millimetres.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct Size {
    pub key: &'static str,
    pub title: &'static str,
    pub width_mm: f64,
    pub height_mm: f64,
}

/// The first one is the default (the size of Phase 2).
pub const SIZES: [Size; 4] = [
    Size {
        key: "89x28",
        title: "89 × 28 mm (Dymo address label)",
        width_mm: 89.0,
        height_mm: 28.0,
    },
    Size {
        key: "62x29",
        title: "62 × 29 mm (Brother QL roll)",
        width_mm: 62.0,
        height_mm: 29.0,
    },
    Size {
        key: "50x25",
        title: "50 × 25 mm (small thermal label)",
        width_mm: 50.0,
        height_mm: 25.0,
    },
    Size {
        key: "70x37",
        title: "70 × 37 mm (A4 sheet, 3 × 8 labels)",
        width_mm: 70.0,
        height_mm: 37.0,
    },
];

/// The A4 sheet size's key: printed as a sheet of all disks.
pub const SHEET: &str = "70x37";

pub fn size(key: Option<&str>) -> anyhow::Result<Size> {
    match key.filter(|k| !k.is_empty()) {
        None => Ok(SIZES[0]),
        Some(k) => SIZES
            .iter()
            .copied()
            .find(|s| s.key == k)
            .ok_or_else(|| anyhow::anyhow!("unknown label size {k:?}")),
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1000.0 && i < UNITS.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.2} {}", UNITS[i])
    }
}

/// A standalone square SVG of a QR code (black on white, with its quiet
/// zone), e.g. for an authenticator app to scan.
pub fn qr_svg(data: &str) -> anyhow::Result<String> {
    let path = qr_path(data, 0.0, 0.0, 100.0)?;
    Ok(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 100 100\" shape-rendering=\"crispEdges\">\
         <rect width=\"100\" height=\"100\" fill=\"#fff\"/>{path}</svg>"
    ))
}

/// The text in a label's QR code: what is known about the disk when the
/// label is printed. Never anything secret, and nothing about what is
/// backed up on it (a lost disk's label tells a finder nothing more).
pub fn qr_note(disk: &Disk, site_name: &str) -> String {
    let mut lines = vec![format!(
        "MagpieBox disk {}",
        disk.name.as_deref().unwrap_or("(not registered)")
    )];
    let mut add = |k: &str, v: Option<String>| {
        if let Some(v) = v.filter(|v| !v.trim().is_empty()) {
            lines.push(format!("{k}: {}", v.trim()));
        }
    };
    add("Model", disk.model.clone());
    add("Serial", disk.serial.clone());
    add("WWN", disk.wwn.clone());
    add(
        "Size",
        Some(match disk.filesystem.as_deref() {
            Some(fs) => format!("{} ({fs})", human_size(disk.size_bytes)),
            None => human_size(disk.size_bytes),
        }),
    );
    // A user's own disk: where on it the backups are.
    add("Backups in folder", disk.folder.clone());
    add("Site", Some(site_name.to_string()));
    add(
        "Registered",
        disk.registered_at
            .as_deref()
            .map(|t| t[..10.min(t.len())].to_string()),
    );
    add("Offsite", disk.offsite.then(|| "yes".to_string()));
    add("Location", disk.location.clone());
    // A long note would make the code too dense to scan on a small label.
    add(
        "Note",
        disk.notes.as_deref().map(|n| {
            let n = n.split_whitespace().collect::<Vec<_>>().join(" ");
            if n.chars().count() > 80 {
                n.chars().take(79).collect::<String>() + "…"
            } else {
                n
            }
        }),
    );
    lines.push(format!("ID: {}", disk.id));
    lines.join("\n")
}

/// QR modules as one SVG path, fitted into a `size`×`size` box at (x, y).
fn qr_path(data: &str, x: f64, y: f64, size: f64) -> anyhow::Result<String> {
    // Medium error correction while the code stays small; a long note
    // gets low correction so its modules stay large enough to print.
    let mut code = QrCode::with_error_correction_level(data.as_bytes(), EcLevel::M)?;
    if code.width() > 49 {
        code = QrCode::with_error_correction_level(data.as_bytes(), EcLevel::L)?;
    }
    let n = code.width();
    let quiet = 2usize;
    let cell = size / (n + 2 * quiet) as f64;
    let colors = code.to_colors();
    let mut d = String::new();
    for (i, c) in colors.iter().enumerate() {
        if *c == Color::Dark {
            let (row, col) = (i / n, i % n);
            let px = x + (col + quiet) as f64 * cell;
            let py = y + (row + quiet) as f64 * cell;
            d.push_str(&format!("M{px:.3},{py:.3}h{cell:.3}v{cell:.3}h-{cell:.3}z"));
        }
    }
    Ok(format!("<path d=\"{d}\" fill=\"#000\"/>"))
}

pub fn svg(disk: &Disk, site_name: &str, sz: Size) -> anyhow::Result<String> {
    let (w, h) = (sz.width_mm, sz.height_mm);
    let name = disk.name.clone().unwrap_or_else(|| "UNREGISTERED".into());
    // The QR code fills the height; the text gets the rest of the width.
    let side = h - 2.0;
    let qr = qr_path(&qr_note(disk, site_name), 1.0, 1.0, side)?;
    let x = side + 2.5;
    let room = w - x - 2.0;
    // Bold capitals are about 0.74 em wide.
    let big = (h * 0.34).min(room / (0.74 * name.chars().count().max(1) as f64));
    let sn = disk.serial.as_deref().unwrap_or("unknown");
    let serial = if room / (0.62 * 2.2) >= (sn.chars().count() + 4) as f64 {
        format!("S/N {sn}")
    } else {
        sn.to_string()
    };
    // Small enough for the whole serial number, but not below ~6 pt.
    let small = (h * 0.115)
        .min(3.4)
        .min(room / (0.62 * serial.chars().count() as f64))
        .max(2.2);
    let fits = |t: String| -> String {
        // Digits and capitals are about 0.62 em wide.
        let max = (room / (0.62 * small)) as usize;
        if t.chars().count() <= max {
            t
        } else {
            t.chars().take(max.saturating_sub(1)).collect::<String>() + "…"
        }
    };
    let line2 = fits(format!(
        "{} · {}",
        human_size(disk.size_bytes),
        disk.filesystem.as_deref().unwrap_or("-")
    ));
    let line3 = fits(serial);
    // The date stays whole: a long site name is the part that is cut.
    let date = disk
        .registered_at
        .as_deref()
        .map(|t| &t[..10.min(t.len())])
        .unwrap_or("not registered");
    let keep = ((room / (0.62 * small)) as usize).saturating_sub(date.chars().count() + 3);
    let site = if site_name.chars().count() > keep {
        site_name
            .chars()
            .take(keep.saturating_sub(1))
            .collect::<String>()
            + "…"
    } else {
        site_name.to_string()
    };
    // On the smallest label there is room for the date alone.
    let line4 = fits(if keep < 4 {
        date.to_string()
    } else {
        format!("{site} · {date}")
    });
    let y1 = h * 0.41;
    let step = small * 1.25;
    let y4 = h - 2.5;
    Ok(format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}mm" height="{h}mm" viewBox="0 0 {w} {h}">
<rect width="{w}" height="{h}" fill="#fff"/>
{qr}
<g font-family="DejaVu Sans, Helvetica, Arial, sans-serif" fill="#000">
<text x="{x:.2}" y="{y1:.2}" font-size="{big:.2}" font-weight="700">{name}</text>
<text x="{x:.2}" y="{y2:.2}" font-size="{small:.2}">{l2}</text>
<text x="{x:.2}" y="{y3:.2}" font-size="{small:.2}">{l3}</text>
<text x="{x:.2}" y="{y4:.2}" font-size="{small:.2}">{l4}</text>
</g>
</svg>
"##,
        y2 = y4 - 2.0 * step,
        y3 = y4 - step,
        name = esc(&name),
        l2 = esc(&line2),
        l3 = esc(&line3),
        l4 = esc(&line4),
    ))
}

/// The page around one label (a roll: one label per page) or an A4 sheet
/// of labels, with the print CSS inline.
pub fn page(title: &str, labels: &[String], sz: Size) -> String {
    let (w, h) = (sz.width_mm, sz.height_mm);
    let (page, body) = if sz.key == SHEET {
        // 3 × 8 labels of 70 × 37 mm fill an A4 page edge to edge.
        (
            "size: A4; margin: 0".to_string(),
            format!(
                "<div class=\"sheet\">{}</div>",
                labels
                    .iter()
                    .map(|l| format!("<div class=\"cell\">{l}</div>"))
                    .collect::<String>()
            ),
        )
    } else {
        (format!("size: {w}mm {h}mm; margin: 0"), labels.concat())
    };
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{t}</title><style>\
         @page {{ {page}; }}\
         html, body {{ margin: 0; padding: 0; background: #fff; }}\
         svg {{ display: block; width: {w}mm; height: {h}mm; break-after: page; }}\
         .sheet {{ display: grid; grid-template-columns: repeat(3, 70mm); grid-auto-rows: 37.125mm; }}\
         .sheet svg {{ break-after: auto; }}\
         .cell {{ break-inside: avoid; }}\
         @media screen {{ body {{ padding: 2rem; background: #eee; }} svg {{ box-shadow: 0 0 4px #999; background: #fff; margin-bottom: 8px; }} }}\
         </style></head><body>{body}</body></html>",
        t = esc(title),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(human_size(4_000_787_030_016), "4.00 TB");
        assert_eq!(human_size(5_000_947_302_400), "5.00 TB");
        assert_eq!(human_size(999), "999 B");
    }

    #[test]
    fn qr_svg_is_an_svg() {
        let s = qr_svg("otpauth://totp/MagpieBox:a?secret=ABC").unwrap();
        assert!(s.starts_with("<svg") && s.ends_with("</svg>") && s.contains("<path"));
    }

    #[test]
    fn label_contains_name_and_escapes() {
        let mut d = super::super::catalog::Disk {
            id: "01a1".into(),
            seq_number: Some(3),
            name: Some("MBX-03".into()),
            serial: Some("<S&N>".into()),
            wwn: None,
            model: None,
            size_bytes: 4_000_787_030_016,
            filesystem: Some("ext4".into()),
            fs_uuid: None,
            fs_label: None,
            state: mb_core::disk::DiskState::OnShelf,
            health: "ok".into(),
            health_detail: None,
            usb_vendor_id: None,
            usb_product_id: None,
            usb_driver: None,
            smart_device_type: None,
            unreliable_serial: false,
            foreign_reason: None,
            first_seen_at: "t".into(),
            registered_at: Some("2026-10-25T12:00:00Z".into()),
            last_seen_at: None,
            last_plugged_at: None,
            free_bytes_last: None,
            total_bytes_last: None,
            notes: None,
            retired_at: None,
            class: "removable".into(),
            kind: "usb_disk".into(),
            smart_accepted: None,
            removed_at: None,
            folder: None,
            location: None,
            enabled: true,
            settings: None,
            offsite: false,
            use_from: false,
            use_store: true,
        };
        let s = svg(&d, "home", SIZES[0]).unwrap();
        assert!(s.contains(">MBX-03<"));
        assert!(s.contains("&lt;S&amp;N&gt;"));
        assert!(s.contains("2026-10-25"));
        assert!(s.contains("width=\"89mm\""));
        for sz in SIZES {
            let s = svg(&d, "a very long site name indeed", sz).unwrap();
            assert!(s.contains(&format!("width=\"{}mm\"", sz.width_mm)), "{s}");
            assert!(s.contains("2026-10-25"), "the date is never cut: {s}");
        }
        assert!(size(Some("nope")).is_err());
        assert_eq!(size(None).unwrap().key, "89x28");
        let sheet = page("x", &["<svg/>".into()], size(Some(SHEET)).unwrap());
        assert!(sheet.contains("size: A4") && sheet.contains("class=\"cell\""));
        let note = qr_note(&d, "home");
        assert!(note.starts_with("MagpieBox disk MBX-03\n"), "{note}");
        assert!(
            note.contains(
                "Serial: <S&N>\nSize: 4.00 TB (ext4)\nSite: home\nRegistered: 2026-10-25\n"
            )
        );
        assert!(note.ends_with("ID: 01a1") && !note.contains("Location"));
        // The fullest note still makes a code a label printer can print.
        d.model = Some("WDC WD40EFRX-68N32N0".into());
        d.wwn = Some("0x50014ee000000000".into());
        d.location = Some("Shelf 2, the blue box".into());
        d.offsite = true;
        d.notes = Some("x ".repeat(400));
        let note = qr_note(&d, "a very long site name indeed");
        assert!(note.contains("Offsite: yes") && note.contains("Note: x x"));
        let code = QrCode::with_error_correction_level(note.as_bytes(), EcLevel::L).unwrap();
        assert!(code.width() <= 61, "version {}", (code.width() - 17) / 4);
        d.name = None;
        assert!(svg(&d, "home", SIZES[0]).unwrap().contains("UNREGISTERED"));
    }
}
