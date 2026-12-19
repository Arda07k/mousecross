use std::path::{Path, PathBuf};

use embed_manifest::{embed_manifest, manifest::ExecutionLevel, new_manifest};

const ICON_SIZES: [u32; 8] = [16, 24, 32, 48, 64, 128, 180, 256];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/logo.svg");

    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let is_windows = std::env::var_os("CARGO_CFG_WINDOWS").is_some();
    let admin = std::env::var_os("CARGO_FEATURE_ADMIN").is_some();

    let rendered = render_logo(Path::new("assets/logo.svg"), &out_dir);
    write_rgba(&out_dir.join("tray_32.rgba"), &rendered, 32);
    write_rgba(&out_dir.join("tray_16.rgba"), &rendered, 16);
    let ico_path = out_dir.join("app.ico");
    std::fs::write(&ico_path, build_ico(&rendered)).expect("write app.ico");

    if is_windows {
        // Always asInvoker. requireAdministrator makes Inno Setup's CreateProcess
        // fail with error 740 ("yükseltme gerekiyor"). We self-elevate in main().
        let _ = admin;
        embed_manifest(new_manifest("MouseCross").requested_execution_level(ExecutionLevel::AsInvoker))
            .expect("failed to embed Windows manifest");

        let mut res = winresource::WindowsResource::new();
        res.set_icon(ico_path.to_str().expect("utf8 path"));
        res.set("ProductName", "MouseCross");
        res.set("FileDescription", "MouseCross - share mouse & keyboard across PCs");
        if let Err(e) = res.compile() {
            // Missing rc.exe should not break the build; the exe just has no icon.
            println!("cargo:warning=icon resource not embedded: {e}");
        }
    }
}

struct Rendered {
    size: u32,
    rgba: Vec<u8>, // straight (non-premultiplied) alpha
}

fn render_logo(svg: &Path, out_dir: &Path) -> Vec<Rendered> {
    use resvg::{tiny_skia, usvg};

    let data = std::fs::read(svg).expect("read assets/logo.svg");
    let tree = usvg::Tree::from_data(&data, &usvg::Options::default()).expect("parse logo.svg");
    let base = tree.size().width().max(tree.size().height());

    ICON_SIZES
        .iter()
        .map(|&size| {
            let mut pixmap = tiny_skia::Pixmap::new(size, size).expect("pixmap");
            let scale = size as f32 / base;
            resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
            if size == 180 {
                let png = pixmap.encode_png().expect("encode phone icon png");
                std::fs::write(out_dir.join("phone_icon.png"), png).expect("phone_icon.png");
            }
            let rgba = pixmap
                .pixels()
                .iter()
                .flat_map(|p| {
                    let c = p.demultiply();
                    [c.red(), c.green(), c.blue(), c.alpha()]
                })
                .collect();
            Rendered { size, rgba }
        })
        .collect()
}

fn write_rgba(path: &Path, rendered: &[Rendered], size: u32) {
    let r = rendered.iter().find(|r| r.size == size).expect("size rendered");
    std::fs::write(path, &r.rgba).expect("write rgba");
}

/// Builds a classic .ico container with 32-bit BMP (BGRA) entries.
fn build_ico(rendered: &[Rendered]) -> Vec<u8> {
    let mut out = Vec::new();
    let count = rendered.len() as u16;
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    out.extend_from_slice(&count.to_le_bytes());

    let images: Vec<Vec<u8>> = rendered.iter().map(bmp_entry).collect();
    let mut offset = 6 + 16 * rendered.len() as u32;
    for (r, img) in rendered.iter().zip(&images) {
        let dim = |s: u32| if s >= 256 { 0u8 } else { s as u8 };
        out.push(dim(r.size));
        out.push(dim(r.size));
        out.push(0); // palette
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bpp
        out.extend_from_slice(&(img.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += img.len() as u32;
    }
    for img in images {
        out.extend_from_slice(&img);
    }
    out
}

fn bmp_entry(r: &Rendered) -> Vec<u8> {
    let (w, h) = (r.size, r.size);
    let mask_row = (w as usize).div_ceil(32) * 4;
    let mut v = Vec::new();
    // BITMAPINFOHEADER
    v.extend_from_slice(&40u32.to_le_bytes());
    v.extend_from_slice(&(w as i32).to_le_bytes());
    v.extend_from_slice(&((h * 2) as i32).to_le_bytes()); // XOR + AND masks
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&32u16.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    v.extend_from_slice(&((w * h * 4) as usize + mask_row * h as usize).to_le_bytes()[..4]);
    v.extend_from_slice(&[0u8; 16]); // x/y ppm, colours used/important
    // pixel rows bottom-up, BGRA
    for y in (0..h as usize).rev() {
        for x in 0..w as usize {
            let i = (y * w as usize + x) * 4;
            let p = &r.rgba[i..i + 4];
            v.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    // AND mask: all zero (alpha channel governs transparency)
    v.extend(std::iter::repeat_n(0u8, mask_row * h as usize));
    v
}
