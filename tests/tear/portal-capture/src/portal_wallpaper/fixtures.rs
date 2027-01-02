// SPDX-License-Identifier: MIT

use std::{
    fs::{self, File},
    io::Write,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};

use kylver_portal::wallpaper::{
    MAX_WALLPAPER_DIM, MAX_WALLPAPER_FILE_BYTES, MAX_WALLPAPER_PATH_BYTES, MAX_WALLPAPER_URI_BYTES,
};
use rustix::fs::{CWD, FileType, Mode, mknodat};
use tempfile::TempDir;

use super::actions::{FileCase, UriCase};

fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65_521;
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + u32::from(byte)) % MOD_ADLER;
        b = (b + a) % MOD_ADLER;
    }
    (b << 16) | a
}

fn push_png_chunk(out: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]) {
    let len = u32::try_from(payload.len()).expect("chunk fits u32");
    out.extend_from_slice(&len.to_be_bytes());
    let crc_start = out.len();
    out.extend_from_slice(tag);
    out.extend_from_slice(payload);
    let crc = crc32(&out[crc_start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn zlib_stored(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + 64);
    out.extend_from_slice(&[0x78, 0x01]);
    let max_block = 65_535_usize;
    let mut offset = 0;
    while offset < raw.len() || raw.is_empty() {
        let end = (offset + max_block).min(raw.len());
        let is_final = end == raw.len();
        out.push(u8::from(is_final));
        let len = u16::try_from(end - offset).expect("block fits u16");
        let nlen = !len;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&nlen.to_le_bytes());
        out.extend_from_slice(&raw[offset..end]);
        offset = end;
        if raw.is_empty() {
            break;
        }
    }
    out.extend_from_slice(&adler32(raw).to_be_bytes());
    out
}

pub fn encode_png_rgba(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    push_png_chunk(&mut out, b"IHDR", &ihdr);

    let row_bytes = 1usize + (width as usize) * 4;
    let mut row = Vec::with_capacity(row_bytes);
    row.push(0);
    for _ in 0..width {
        row.extend_from_slice(&rgba);
    }
    let mut raw = Vec::with_capacity(row_bytes * (height as usize));
    for _ in 0..height {
        raw.extend_from_slice(&row);
    }
    let idat = zlib_stored(&raw);
    push_png_chunk(&mut out, b"IDAT", &idat);
    push_png_chunk(&mut out, b"IEND", &[]);
    out
}

pub fn crafted_png_header(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    push_png_chunk(&mut out, b"IHDR", &ihdr);
    push_png_chunk(&mut out, b"IEND", &[]);
    out
}

pub fn corrupt_png_idat(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    push_png_chunk(&mut out, b"IHDR", &ihdr);
    push_png_chunk(&mut out, b"IDAT", &[0x78, 0x9c, 0xde, 0xad, 0xbe, 0xef]);
    push_png_chunk(&mut out, b"IEND", &[]);
    out
}

pub fn encode_bmp_24(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
    let row_stride = (width * 3).div_ceil(4) * 4;
    let pixel_bytes = row_stride * height;
    let file_size = 54 + pixel_bytes;
    let mut out = Vec::with_capacity(file_size as usize);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&file_size.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&54_u32.to_le_bytes());
    out.extend_from_slice(&40_u32.to_le_bytes());
    out.extend_from_slice(&i32::try_from(width).expect("w").to_le_bytes());
    out.extend_from_slice(&i32::try_from(height).expect("h").to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&24_u16.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&pixel_bytes.to_le_bytes());
    out.extend_from_slice(&2835_u32.to_le_bytes());
    out.extend_from_slice(&2835_u32.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    let pad = (row_stride - width * 3) as usize;
    for _ in 0..height {
        for _ in 0..width {
            out.extend_from_slice(&[rgb[2], rgb[1], rgb[0]]);
        }
        out.resize(out.len() + pad, 0);
    }
    out
}

pub fn encode_gif_1x1() -> Vec<u8> {
    vec![
        b'G', b'I', b'F', b'8', b'9', b'a', 0x01, 0x00, 0x01, 0x00, 0x80, 0x00, 0x00, 0x22, 0x88,
        0xcc, 0x00, 0x00, 0x00, 0x2c, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x02,
        0x02, 0x44, 0x01, 0x00, 0x3b,
    ]
}

struct BitWriter {
    bytes: Vec<u8>,
    cur: u8,
    bits: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            cur: 0,
            bits: 0,
        }
    }

    fn write_bits(&mut self, value: u32, count: u8) {
        for idx in 0..count {
            let bit = ((value >> idx) & 1) as u8;
            self.cur |= bit << self.bits;
            self.bits += 1;
            if self.bits == 8 {
                self.bytes.push(self.cur);
                self.cur = 0;
                self.bits = 0;
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.bytes.push(self.cur);
        }
        self.bytes
    }
}

pub fn encode_webp_vp8l_1x1(rgba: [u8; 4]) -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.write_bits(0, 1);
    bw.write_bits(0, 1);
    bw.write_bits(0, 1);
    for sym in [rgba[1], rgba[0], rgba[2], rgba[3], 0] {
        bw.write_bits(1, 1);
        bw.write_bits(0, 1);
        bw.write_bits(1, 1);
        bw.write_bits(u32::from(sym), 8);
    }
    let bitstream = bw.finish();
    let mut vp8l = Vec::with_capacity(5 + bitstream.len());
    vp8l.push(0x2f);
    vp8l.extend_from_slice(&0_u32.to_le_bytes());
    vp8l.extend_from_slice(&bitstream);

    let chunk_size = u32::try_from(vp8l.len()).expect("vp8l len");
    let padded_len = vp8l.len() + (vp8l.len() % 2);
    let riff_size = u32::try_from(4 + 8 + padded_len).expect("riff len");

    let mut out = Vec::with_capacity(12 + 8 + padded_len);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(b"VP8L");
    out.extend_from_slice(&chunk_size.to_le_bytes());
    out.extend_from_slice(&vp8l);
    if vp8l.len() % 2 == 1 {
        out.push(0);
    }
    out
}

pub fn encode_jpeg_1x1_gray() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0xff, 0xd8]);
    out.extend_from_slice(&[0xff, 0xe0, 0x00, 0x10]);
    out.extend_from_slice(b"JFIF\0");
    out.extend_from_slice(&[0x01, 0x01, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00]);
    out.extend_from_slice(&[0xff, 0xdb, 0x00, 0x43, 0x00]);
    out.extend_from_slice(&[16_u8; 64]);
    out.extend_from_slice(&[
        0xff, 0xc0, 0x00, 0x0b, 0x08, 0x00, 0x01, 0x00, 0x01, 0x01, 0x01, 0x11, 0x00,
    ]);
    out.extend_from_slice(&[0xff, 0xc4, 0x00, 0x14, 0x00]);
    out.extend_from_slice(&[
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00,
    ]);
    out.extend_from_slice(&[0xff, 0xc4, 0x00, 0x14, 0x10]);
    out.extend_from_slice(&[
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00,
    ]);
    out.extend_from_slice(&[0xff, 0xda, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3f, 0x00]);
    out.extend_from_slice(&[0x00, 0xff, 0xd9]);
    out
}

pub fn file_uri(path: &Path) -> String {
    kylver_portal::screenshot::path_to_file_uri(path).expect("valid file URI")
}

pub struct WallpaperFixtures {
    pub root: PathBuf,
    pub preview_root: PathBuf,
    pub symlink_preview_root: PathBuf,
    pub symlink_preview_target: PathBuf,
    pub valid_png_small: PathBuf,
    pub valid_png_large: PathBuf,
    pub valid_png_1x1: PathBuf,
    pub valid_png_space: PathBuf,
    pub valid_jpeg: PathBuf,
    pub valid_webp: PathBuf,
    pub valid_bmp: PathBuf,
    pub valid_gif: PathBuf,
    pub valid_bidi_png: PathBuf,
    pub missing: PathBuf,
    pub symlink_png: PathBuf,
    pub dir_png: PathBuf,
    pub fifo_png: PathBuf,
    pub empty_png: PathBuf,
    pub oversized_sparse_png: PathBuf,
    pub svg_file: PathBuf,
    pub txt_file: PathBuf,
    pub avif_file: PathBuf,
    pub exr_file: PathBuf,
    pub corrupt_magic_png: PathBuf,
    pub corrupt_idat_png: PathBuf,
    pub mismatch_jpeg_in_png: PathBuf,
    pub dim_zero_png: PathBuf,
    pub dim_over_width_png: PathBuf,
    pub dim_over_alloc_png: PathBuf,
    pub dim_bomb_png: PathBuf,
    pub symlink_parent_png: PathBuf,
}

impl WallpaperFixtures {
    pub fn create(tmp: &TempDir) -> Result<Self, String> {
        let root = tmp.path().join("fixtures");
        fs::create_dir_all(&root).map_err(|e| format!("create fixtures dir: {e}"))?;

        let preview_root = tmp.path().join("wp-previews");
        let symlink_preview_target = tmp.path().join("preview-symlink-target");
        fs::create_dir_all(&symlink_preview_target).map_err(|e| format!("create target: {e}"))?;
        let symlink_preview_root = tmp.path().join("wp-previews-link");
        symlink(&symlink_preview_target, &symlink_preview_root)
            .map_err(|e| format!("symlink preview root: {e}"))?;

        let valid_png_small = root.join("scene.png");
        fs::write(
            &valid_png_small,
            encode_png_rgba(64, 48, [0x22, 0x88, 0xcc, 0xff]),
        )
        .map_err(|e| format!("write small png: {e}"))?;
        let valid_png_large = root.join("wide.png");
        fs::write(
            &valid_png_large,
            encode_png_rgba(1024, 576, [0x33, 0x99, 0x55, 0xff]),
        )
        .map_err(|e| format!("write large png: {e}"))?;
        let valid_png_1x1 = root.join("tiny.png");
        fs::write(
            &valid_png_1x1,
            encode_png_rgba(1, 1, [0xff, 0xaa, 0x00, 0xff]),
        )
        .map_err(|e| format!("write 1x1 png: {e}"))?;
        let valid_png_space = root.join("my wallpaper.png");
        fs::write(
            &valid_png_space,
            encode_png_rgba(16, 12, [0x55, 0x66, 0x77, 0xff]),
        )
        .map_err(|e| format!("write space png: {e}"))?;

        let valid_jpeg = root.join("photo.jpg");
        let jpeg_bytes = encode_jpeg_1x1_gray();
        fs::write(&valid_jpeg, &jpeg_bytes).map_err(|e| format!("write jpeg: {e}"))?;
        let valid_webp = root.join("lossless.webp");
        fs::write(&valid_webp, encode_webp_vp8l_1x1([0x11, 0x77, 0xbb, 0xff]))
            .map_err(|e| format!("write webp: {e}"))?;
        let valid_bmp = root.join("bitmap.bmp");
        fs::write(&valid_bmp, encode_bmp_24(8, 6, [0x80, 0x40, 0x20]))
            .map_err(|e| format!("write bmp: {e}"))?;
        let valid_gif = root.join("anim.gif");
        fs::write(&valid_gif, encode_gif_1x1()).map_err(|e| format!("write gif: {e}"))?;
        let valid_bidi_png = root.join("photo\u{202e}gnp.png");
        fs::write(
            &valid_bidi_png,
            encode_png_rgba(12, 12, [0x44, 0xaa, 0x88, 0xff]),
        )
        .map_err(|e| format!("write bidi png: {e}"))?;

        let missing = root.join("missing.png");
        let symlink_png = root.join("link.png");
        symlink(&valid_png_small, &symlink_png).map_err(|e| format!("symlink png: {e}"))?;
        let dir_png = root.join("dir.png");
        fs::create_dir(&dir_png).map_err(|e| format!("dir png: {e}"))?;
        let fifo_png = root.join("fifo.png");
        mknodat(
            CWD,
            &fifo_png,
            FileType::Fifo,
            Mode::from_raw_mode(0o600),
            0,
        )
        .map_err(|e| format!("mkfifo: {e}"))?;
        let empty_png = root.join("empty.png");
        fs::write(&empty_png, b"").map_err(|e| format!("empty png: {e}"))?;

        let oversized_sparse_png = root.join("huge.png");
        let mut sparse =
            File::create(&oversized_sparse_png).map_err(|e| format!("create sparse file: {e}"))?;
        sparse
            .set_len(MAX_WALLPAPER_FILE_BYTES + 1)
            .map_err(|e| format!("set_len sparse file: {e}"))?;
        sparse.flush().map_err(|e| format!("flush sparse: {e}"))?;

        let svg_file = root.join("vec.svg");
        fs::write(&svg_file, b"<svg xmlns='http://www.w3.org/2000/svg'/>")
            .map_err(|e| format!("svg: {e}"))?;
        let txt_file = root.join("note.txt");
        fs::write(&txt_file, b"plain text").map_err(|e| format!("txt: {e}"))?;
        let avif_file = root.join("pic.avif");
        fs::write(&avif_file, b"fake avif").map_err(|e| format!("avif: {e}"))?;
        let exr_file = root.join("hdr.exr");
        fs::write(&exr_file, b"fake exr").map_err(|e| format!("exr: {e}"))?;

        let corrupt_magic_png = root.join("corrupt-magic.png");
        fs::write(&corrupt_magic_png, b"PK\x03\x04not a png at all")
            .map_err(|e| format!("corrupt magic: {e}"))?;
        let corrupt_idat_png = root.join("corrupt-idat.png");
        fs::write(&corrupt_idat_png, corrupt_png_idat(8, 8))
            .map_err(|e| format!("corrupt idat: {e}"))?;
        let mismatch_jpeg_in_png = root.join("mismatch.png");
        fs::write(&mismatch_jpeg_in_png, &jpeg_bytes).map_err(|e| format!("mismatch png: {e}"))?;

        let dim_zero_png = root.join("zero.png");
        fs::write(&dim_zero_png, crafted_png_header(0, 10))
            .map_err(|e| format!("zero dim png: {e}"))?;
        let dim_over_width_png = root.join("over-width.png");
        fs::write(
            &dim_over_width_png,
            crafted_png_header(MAX_WALLPAPER_DIM + 1, 1),
        )
        .map_err(|e| format!("over width png: {e}"))?;
        let dim_over_alloc_png = root.join("over-alloc.png");
        fs::write(
            &dim_over_alloc_png,
            crafted_png_header(MAX_WALLPAPER_DIM, 4097),
        )
        .map_err(|e| format!("over alloc png: {e}"))?;
        let dim_bomb_png = root.join("bomb.png");
        fs::write(&dim_bomb_png, crafted_png_header(20_000, 20_000))
            .map_err(|e| format!("bomb png: {e}"))?;

        let real_sub = root.join("real-sub");
        fs::create_dir(&real_sub).map_err(|e| format!("real-sub: {e}"))?;
        let real_inner = real_sub.join("nested.png");
        fs::write(
            &real_inner,
            encode_png_rgba(12, 12, [0x99, 0x33, 0xcc, 0xff]),
        )
        .map_err(|e| format!("nested png: {e}"))?;
        let link_sub = root.join("link-sub");
        symlink(&real_sub, &link_sub).map_err(|e| format!("link-sub: {e}"))?;
        let symlink_parent_png = link_sub.join("nested.png");

        Ok(Self {
            root,
            preview_root,
            symlink_preview_root,
            symlink_preview_target,
            valid_png_small,
            valid_png_large,
            valid_png_1x1,
            valid_png_space,
            valid_jpeg,
            valid_webp,
            valid_bmp,
            valid_gif,
            valid_bidi_png,
            missing,
            symlink_png,
            dir_png,
            fifo_png,
            empty_png,
            oversized_sparse_png,
            svg_file,
            txt_file,
            avif_file,
            exr_file,
            corrupt_magic_png,
            corrupt_idat_png,
            mismatch_jpeg_in_png,
            dim_zero_png,
            dim_over_width_png,
            dim_over_alloc_png,
            dim_bomb_png,
            symlink_parent_png,
        })
    }

    pub fn path_for(&self, case: FileCase) -> &Path {
        match case {
            FileCase::ValidPngSmall => &self.valid_png_small,
            FileCase::ValidPngLarge => &self.valid_png_large,
            FileCase::ValidPng1x1 => &self.valid_png_1x1,
            FileCase::ValidJpeg => &self.valid_jpeg,
            FileCase::ValidWebp => &self.valid_webp,
            FileCase::ValidBmp => &self.valid_bmp,
            FileCase::ValidGif => &self.valid_gif,
            FileCase::ValidBidiFilename => &self.valid_bidi_png,
            FileCase::Missing => &self.missing,
            FileCase::Symlink => &self.symlink_png,
            FileCase::Directory => &self.dir_png,
            FileCase::Fifo => &self.fifo_png,
            FileCase::EmptyFile => &self.empty_png,
            FileCase::OversizedSparse => &self.oversized_sparse_png,
            FileCase::UnsupportedSvg => &self.svg_file,
            FileCase::UnsupportedTxt => &self.txt_file,
            FileCase::UnsupportedAvif => &self.avif_file,
            FileCase::UnsupportedExr => &self.exr_file,
            FileCase::CorruptMagic => &self.corrupt_magic_png,
            FileCase::CorruptPngIdat => &self.corrupt_idat_png,
            FileCase::MismatchedJpegInPng => &self.mismatch_jpeg_in_png,
            FileCase::DimZero => &self.dim_zero_png,
            FileCase::DimOverWidth => &self.dim_over_width_png,
            FileCase::DimOverAlloc => &self.dim_over_alloc_png,
            FileCase::DimBomb => &self.dim_bomb_png,
            FileCase::SymlinkParentDir => &self.symlink_parent_png,
        }
    }

    pub fn uri_for(&self, case: UriCase) -> String {
        let valid_path = self.valid_png_small.display();
        match case {
            UriCase::ValidEmptyAuth => file_uri(&self.valid_png_small),
            UriCase::ValidLocalhost => format!("file://localhost{valid_path}"),
            UriCase::ValidPercentSpace => file_uri(&self.valid_png_space),
            UriCase::ValidUppercaseScheme => format!("FILE://{valid_path}"),
            UriCase::Empty => String::new(),
            UriCase::NonFileHttp => format!("https://example.com{valid_path}"),
            UriCase::RawPath => self.valid_png_small.to_string_lossy().into_owned(),
            UriCase::BadAuthority => format!("file://evil.example{valid_path}"),
            UriCase::BadAuthorityIp => format!("file://127.0.0.1{valid_path}"),
            UriCase::MissingPath => "file://localhost".to_owned(),
            UriCase::Query => format!("file://{valid_path}?raw=1"),
            UriCase::Fragment => format!("file://{valid_path}#frag"),
            UriCase::TruncatedPercent => format!("file://{}/a%2.png", self.root.display()),
            UriCase::BadHexPercent => format!("file://{}/a%2G.png", self.root.display()),
            UriCase::RawNul => format!("file://{}/a\0.png", self.root.display()),
            UriCase::RawNewline => format!("file://{}/a\n.png", self.root.display()),
            UriCase::EncodedNul => format!("file://{}/a%00.png", self.root.display()),
            UriCase::EncodedNewline => format!("file://{}/a%0A.png", self.root.display()),
            UriCase::EncodedDel => format!("file://{}/a%7F.png", self.root.display()),
            UriCase::EncodedC1Control => format!("file://{}/a%C2%85.png", self.root.display()),
            UriCase::ParentTraversal => format!("file://{}/../scene.png", self.root.display()),
            UriCase::EncodedTraversal => {
                format!("file://{}/%2e%2e/scene.png", self.root.display())
            }
            UriCase::RelativePath => "file://relative/path.png".to_owned(),
            UriCase::OversizedPath => {
                format!("file:///{}.png", "a".repeat(MAX_WALLPAPER_PATH_BYTES))
            }
            UriCase::OversizedUri => format!("file:///{}.png", "b".repeat(MAX_WALLPAPER_URI_BYTES)),
            UriCase::InvalidUtf8Percent => format!("file://{}/%FF.png", self.root.display()),
        }
    }
}

pub fn count_entries(dir: &Path) -> Result<usize, String> {
    if !dir.exists() {
        return Ok(0);
    }
    let mut count = 0usize;
    for entry in fs::read_dir(dir).map_err(|e| format!("read_dir {}: {e}", dir.display()))? {
        let entry = entry.map_err(|e| format!("dir entry: {e}"))?;
        let path = entry.path();
        if path.is_dir() {
            count += 1 + count_entries(&path)?;
        } else {
            count += 1;
        }
    }
    Ok(count)
}

pub fn verify_pinned_root(dir: &Path) -> Result<(), String> {
    if !dir.exists() {
        return Ok(());
    }
    use std::os::unix::fs::PermissionsExt;
    for entry in fs::read_dir(dir).map_err(|e| format!("read_dir {}: {e}", dir.display()))? {
        let entry = entry.map_err(|e| format!("dir entry: {e}"))?;
        let path = entry.path();
        let meta =
            fs::symlink_metadata(&path).map_err(|e| format!("stat {}: {e}", path.display()))?;
        if meta.file_type().is_dir() {
            return Err(format!("leftover preview directory {}", path.display()));
        }
        if !meta.file_type().is_file() {
            return Err(format!("unexpected non-file entry {}", path.display()));
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("wp-") {
            return Err(format!("unexpected temp/non-pinned file {name}"));
        }
        let mode = meta.permissions().mode() & 0o777;
        if mode != 0o600 {
            return Err(format!("pinned file {name} has mode {mode:o}, want 600"));
        }
    }
    Ok(())
}
