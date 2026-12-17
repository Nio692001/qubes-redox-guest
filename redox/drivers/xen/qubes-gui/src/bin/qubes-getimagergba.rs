//! qubes.GetImageRGBA for Redox (appmenu integration): an icon for the Qubes app menu, as raw RGBA.
//!
//! Reads one line: a file path, or `xdgicon:<name>` (looked up as `<name>.png` under
//! /usr/share/icons, the largest found). Answers `<width> <height>\n` and then
//! width*height*4 bytes of RGBA, as the Linux service does. PNG only (Redox's icons are PNG);
//! larger than 512 pixels is scaled down.

use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

const MAX: u32 = 512;

fn find_icon(dir: &Path, name: &str, best: &mut Option<(u64, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let path = e.path();
        if path.is_dir() {
            find_icon(&path, name, best);
        } else if path
            .file_name()
            .is_some_and(|f| f == format!("{name}.png").as_str())
        {
            let size = e.metadata().map(|m| m.len()).unwrap_or(0);
            if best.as_ref().is_none_or(|(s, _)| size > *s) {
                *best = Some((size, path));
            }
        }
    }
}

fn rgba(path: &Path) -> Result<(u32, u32, Vec<u8>), String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut decoder = png::Decoder::new(file);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let (w, h) = (info.width, info.height);
    let px = &buf[..info.buffer_size()];
    let out: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => px.to_vec(),
        png::ColorType::Rgb => px.chunks(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => px
            .chunks(2)
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        png::ColorType::Grayscale => px.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return Err("indexed PNG after expansion".into()),
    };
    if w <= MAX && h <= MAX {
        return Ok((w, h, out));
    }
    // Nearest-neighbour downscale to fit MAX x MAX.
    let s = (w.max(h) as f64) / MAX as f64;
    let (nw, nh) = (((w as f64) / s) as u32, ((h as f64) / s) as u32);
    let mut small = Vec::with_capacity((nw * nh * 4) as usize);
    for y in 0..nh {
        for x in 0..nw {
            let (sx, sy) = (((x as f64) * s) as u32, ((y as f64) * s) as u32);
            let i = ((sy * w + sx) * 4) as usize;
            small.extend_from_slice(&out[i..i + 4]);
        }
    }
    Ok((nw, nh, small))
}

fn main() {
    let mut line = String::new();
    if io::stdin().lock().read_line(&mut line).is_err() {
        std::process::exit(1);
    }
    let line = line.trim_end();
    let path = if let Some(name) = line.strip_prefix("xdgicon:") {
        let mut best = None;
        find_icon(Path::new("/usr/share/icons"), name, &mut best);
        match best {
            Some((_, p)) => p,
            None => std::process::exit(1),
        }
    } else {
        PathBuf::from(line)
    };
    match rgba(&path) {
        Ok((w, h, data)) => {
            let mut out = io::stdout().lock();
            let _ = write!(out, "{w} {h}\n");
            let _ = out.write_all(&data);
        }
        Err(e) => {
            eprintln!("qubes.GetImageRGBA: {e}");
            std::process::exit(1);
        }
    }
}
