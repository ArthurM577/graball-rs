// The app icon, drawn in code so it is crisp at every size.
// Also included by build.rs to produce the .ico embedded in the .exe,
// so this file must only use the standard library.

/// RGBA pixels of the icon: a dark rounded tile with a rust-coloured gear
/// (a nod to Rust, drawn from scratch, not the Rust logo) and a white
/// "download into tray" arrow in its centre.
pub fn icon_rgba(size: u32) -> Vec<u8> {
    let s = size as f32;
    let ss = 5; // supersampling per axis
    let mut out = vec![0u8; (size * size * 4) as usize];
    let radius = s * 0.23;
    let tile_top = [0x31 as f32, 0x32 as f32, 0x44 as f32];
    let tile_bottom = [0x16 as f32, 0x16 as f32, 0x22 as f32];
    let gear_top = [0xff as f32, 0xa0 as f32, 0x5a as f32];
    let gear_bottom = [0xc8 as f32, 0x46 as f32, 0x14 as f32];

    let inside_tile = |x: f32, y: f32| -> bool {
        let m = s * 0.03;
        let (x0, y0, x1, y1) = (m, m, s - m, s - m);
        if x < x0 || x > x1 || y < y0 || y > y1 {
            return false;
        }
        let cx = x.clamp(x0 + radius, x1 - radius);
        let cy = y.clamp(y0 + radius, y1 - radius);
        (x - cx).powi(2) + (y - cy).powi(2) <= radius * radius
    };
    // a 12-tooth gear ring around the centre
    let inside_gear = |u: f32, v: f32| -> bool {
        let (dx, dy) = (u - 0.5, v - 0.5);
        let r = (dx * dx + dy * dy).sqrt();
        let a = dy.atan2(dx);
        let tooth = (12.0 * a).cos() > 0.05;
        let outer = if tooth { 0.415 } else { 0.335 };
        r <= outer && r >= 0.225
    };
    // white arrow and tray inside the gear's hole
    let inside_mark = |u: f32, v: f32| -> bool {
        let shaft = (u - 0.5).abs() <= 0.036 && (0.345..=0.52).contains(&v);
        let head = {
            let t = (v - 0.46) / 0.15;
            (0.0..=1.0).contains(&t) && (u - 0.5).abs() <= 0.105 * (1.0 - t)
        };
        let tray = (0.635..=0.672).contains(&v) && (0.395..=0.605).contains(&u);
        shaft || head || tray
    };

    for py in 0..size {
        for px in 0..size {
            let (mut a_tile, mut a_gear, mut a_mark) = (0u32, 0u32, 0u32);
            for sy in 0..ss {
                for sx in 0..ss {
                    let x = px as f32 + (sx as f32 + 0.5) / ss as f32;
                    let y = py as f32 + (sy as f32 + 0.5) / ss as f32;
                    if inside_tile(x, y) {
                        a_tile += 1;
                        let (u, v) = (x / s, y / s);
                        if inside_gear(u, v) {
                            a_gear += 1;
                        } else if inside_mark(u, v) {
                            a_mark += 1;
                        }
                    }
                }
            }
            if a_tile == 0 {
                continue;
            }
            let total = (ss * ss) as f32;
            let tile = a_tile as f32 / total;
            let g = a_gear as f32 / a_tile as f32;
            let w = a_mark as f32 / a_tile as f32;
            let t = py as f32 / s;
            let i = ((py * size + px) * 4) as usize;
            for c in 0..3 {
                let bg = tile_top[c] * (1.0 - t) + tile_bottom[c] * t;
                let gear = gear_top[c] * (1.0 - t) + gear_bottom[c] * t;
                let v = bg * (1.0 - g - w) + gear * g + 255.0 * w;
                out[i + c] = v.round().clamp(0.0, 255.0) as u8;
            }
            out[i + 3] = (tile * 255.0).round() as u8;
        }
    }
    out
}
/// The icon as a PNG file (uncompressed deflate, no extra crates needed).
pub fn png_bytes(size: u32) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut c = 0xffff_ffffu32;
        for &b in data {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            }
        }
        !c
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32(&body).to_be_bytes());
    }
    let rgba = icon_rgba(size);
    let mut raw = Vec::new();
    for y in 0..size as usize {
        raw.push(0u8); // no filter
        raw.extend_from_slice(&rgba[y * size as usize * 4..(y + 1) * size as usize * 4]);
    }
    // zlib stream with stored (uncompressed) blocks
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65_535).collect();
    for (i, b) in blocks.iter().enumerate() {
        z.push(if i + 1 == blocks.len() { 1 } else { 0 });
        z.extend_from_slice(&(b.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(b.len() as u16)).to_le_bytes());
        z.extend_from_slice(b);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65_521;
        b = (b + a) % 65_521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&size.to_be_bytes());
    ihdr.extend_from_slice(&size.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

/// A multi-size Windows .ico (32-bit BMP entries).
pub fn ico_bytes() -> Vec<u8> {
    let sizes = [16u32, 24, 32, 48, 64, 128, 256];
    let mut images: Vec<Vec<u8>> = Vec::new();
    for &sz in &sizes {
        let rgba = icon_rgba(sz);
        let mut img = Vec::new();
        let mask_row = ((sz + 31) / 32) * 4;
        let pixel_bytes = sz * sz * 4;
        let mask_bytes = mask_row * sz;
        // BITMAPINFOHEADER
        img.extend_from_slice(&40u32.to_le_bytes());
        img.extend_from_slice(&(sz as i32).to_le_bytes());
        img.extend_from_slice(&((sz * 2) as i32).to_le_bytes());
        img.extend_from_slice(&1u16.to_le_bytes());
        img.extend_from_slice(&32u16.to_le_bytes());
        img.extend_from_slice(&0u32.to_le_bytes());
        img.extend_from_slice(&(pixel_bytes + mask_bytes).to_le_bytes());
        img.extend_from_slice(&[0u8; 16]);
        // pixels, bottom-up, BGRA
        for y in (0..sz).rev() {
            for x in 0..sz {
                let i = ((y * sz + x) * 4) as usize;
                img.extend_from_slice(&[rgba[i + 2], rgba[i + 1], rgba[i], rgba[i + 3]]);
            }
        }
        img.extend(std::iter::repeat(0u8).take(mask_bytes as usize));
        images.push(img);
    }
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len() as u32;
    for (sz, img) in sizes.iter().zip(&images) {
        let d = if *sz >= 256 { 0u8 } else { *sz as u8 };
        out.extend_from_slice(&[d, d, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(img.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += img.len() as u32;
    }
    for img in images {
        out.extend_from_slice(&img);
    }
    out
}
