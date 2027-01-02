//! Fixed QR version 5-L, byte mode, mask 0. One Reed-Solomon block covers the entire payload.
use std::io::{IsTerminal, Write};

const SIZE: usize = 37;
const DATA: usize = 108;
const PARITY: usize = 26;
type Matrix = [[bool; SIZE]; SIZE];

// QR's GF(256) uses x^8 + x^4 + x^3 + x^2 + 1.
fn mul(mut x: u8, mut y: u8) -> u8 {
    let mut product = 0;
    while y != 0 {
        if y & 1 != 0 { product ^= x; }
        x = (x << 1) ^ if x & 0x80 != 0 { 0x1d } else { 0 };
        y >>= 1;
    }
    product
}

fn codewords(payload: &[u8]) -> Option<[u8; DATA + PARITY]> {
    if payload.len() > DATA - 2 { return None; }
    let mut words = [0; DATA + PARITY];
    // 4-bit mode, 8-bit length, bytes, 4-bit terminator, alternating pad bytes.
    words[0] = 0x40 | (payload.len() >> 4) as u8;
    words[1] = (payload.len() as u8) << 4;
    for (i, byte) in payload.iter().enumerate() {
        words[i + 1] |= byte >> 4;
        words[i + 2] = byte << 4;
    }
    for (i, pad) in words[payload.len() + 2..DATA].iter_mut().enumerate() {
        *pad = [0xec, 0x11][i % 2];
    }
    // Multiply the generator by (x + alpha^i) for each consecutive root.
    let mut generator = [0; PARITY + 1];
    generator[0] = 1;
    let mut root = 1;
    for i in 1..=PARITY {
        for j in (1..=i).rev() { generator[j] ^= mul(generator[j - 1], root); }
        root = mul(root, 2);
    }
    let mut remainder = words;
    for i in 0..DATA {
        let factor = remainder[i];
        for j in 1..=PARITY { remainder[i + j] ^= mul(generator[j], factor); }
    }
    words[DATA..].copy_from_slice(&remainder[DATA..]);
    Some(words)
}

fn matrix(payload: &[u8]) -> Option<Matrix> {
    let words = codewords(payload)?;
    let mut pixels = [[false; SIZE]; SIZE];
    let mut reserved = pixels;
    let mut put = |x: usize, y: usize, black| {
        pixels[y][x] = black;
        reserved[y][x] = true;
    };
    for i in 0..SIZE {
        put(i, 6, i % 2 == 0);
        put(6, i, i % 2 == 0);
    }
    for (cx, cy) in [(3, 3), (SIZE - 4, 3), (3, SIZE - 4)] {
        for y in cy.saturating_sub(4)..=(cy + 4).min(SIZE - 1) {
            for x in cx.saturating_sub(4)..=(cx + 4).min(SIZE - 1) {
                let radius = x.abs_diff(cx).max(y.abs_diff(cy));
                put(x, y, radius != 2 && radius != 4);
            }
        }
    }
    for y in 28usize..=32 {
        for x in 28usize..=32 { put(x, y, x.abs_diff(30).max(y.abs_diff(30)) != 1); }
    }
    // BCH-protected, masked format information for level L and mask 000, LSB first.
    for i in 0..15 {
        let bit = (0x77c4 >> i) & 1 != 0;
        match i {
            0..=5 => put(8, i, bit),
            6..=7 => put(8, i + 1, bit),
            8 => put(7, 8, bit),
            _ => put(14 - i, 8, bit),
        }
        if i < 8 { put(SIZE - 1 - i, 8, bit); } else { put(8, SIZE - 15 + i, bit); }
    }
    put(8, SIZE - 8, true);
    let mut index = 0;
    let mut right = SIZE - 1;
    let mut up = true;
    while right > 0 {
        if right == 6 { right -= 1; }
        for row in 0..SIZE {
            let y = if up { SIZE - 1 - row } else { row };
            for x in [right, right - 1] {
                if reserved[y][x] { continue; }
                let byte = words.get(index / 8).copied().unwrap_or(0);
                pixels[y][x] = (byte >> (7 - index % 8) & 1 != 0) ^ ((x + y) % 2 == 0);
                index += 1;
            }
        }
        up = !up;
        right = right.saturating_sub(2);
    }
    debug_assert_eq!(index, words.len() * 8 + 7);
    Some(pixels)
}

fn render(pixels: &Matrix, terminal: bool) -> String {
    let mut output = String::new();
    // Four white modules of quiet zone on every side. Force polarity on dark terminals.
    for y in (0..SIZE + 8).step_by(2) {
        if terminal { output.push_str("\x1b[30;107m"); }
        for x in 0..SIZE + 8 {
            let black = |row: usize| (4..SIZE + 4).contains(&x) && (4..SIZE + 4).contains(&row) && pixels[row - 4][x - 4];
            output.push(match (black(y), black(y + 1)) {
                (true, true) => '█', (true, false) => '▀', (false, true) => '▄', (false, false) => ' ',
            });
        }
        if terminal { output.push_str("\x1b[0m"); }
        output.push('\n');
    }
    output
}

pub(super) fn show(name: &str, password: &str) -> anyhow::Result<()> {
    let payload = format!("WIFI:T:ADB;S:{name};P:{password};;");
    let pixels = matrix(payload.as_bytes()).ok_or_else(|| anyhow::anyhow!("QR payload too long"))?;
    let mut out = std::io::stdout().lock();
    let image = render(&pixels, out.is_terminal());
    writeln!(out, "{}", phone_use_l10n::tr!(
        "请在安卓「开发者选项 → 无线调试 → 使用二维码配对设备」中扫码。请勿分享二维码。",
        "Scan in Android Developer options → Wireless debugging → Pair device with QR code. Keep this code private."
    ))?;
    out.write_all(image.as_bytes())?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wifi_qr_byte_mode_and_parity_cover_the_whole_block() {
        let words = codewords(b"ABC").unwrap();
        assert_eq!(&words[..7], &[0x40, 0x34, 0x14, 0x24, 0x30, 0xec, 0x11]);
        let mut root = 1;
        for _ in 0..PARITY {
            assert_eq!(words.iter().fold(0, |v, b| mul(v, root) ^ b), 0);
            root = mul(root, 2);
        }
        assert!(matrix(&[0; 80]).is_some());
        assert!(matrix(&[0; 107]).is_none());
    }

    #[test]
    fn wifi_qr_matrix_format_finders_data_and_quiet_zone() {
        let m = matrix(b"WIFI:T:ADB;S:studio-a;P:123;;").unwrap();
        let row = |y: usize| m[y].map(|b| if b { '#' } else { '.' }).into_iter().collect::<String>();
        assert_eq!(&row(0)[..9], "#######..");
        assert_eq!(&row(3)[..8], "#.###.#.");
        assert_eq!(&row(8)[..9], "###.#####");
        assert_eq!(&row(30)[28..33], "#.#.#");
        assert!(m[36][36] && m[36][35] && !m[35][36] && m[35][35]);
        let image = render(&m, false);
        assert_eq!(image.lines().count(), 23);
        assert!(image.lines().all(|l| l.chars().count() == 45 && l.starts_with("    ") && l.ends_with("    ")));
        assert!(image.lines().take(2).all(|l| l.trim().is_empty()));
        assert!(render(&m, true).starts_with("\x1b[30;107m"));
    }
}
