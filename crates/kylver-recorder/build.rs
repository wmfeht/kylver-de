// SPDX-License-Identifier: MIT

use std::path::PathBuf;

const LIBAV_DEPS: &[&str] = &[
    "libavcodec",
    "libavformat",
    "libavutil",
    "libavfilter",
    "libswresample",
];

fn main() {
    println!("cargo::rustc-check-cfg=cfg(has_libav)");
    println!("cargo::rerun-if-env-changed=KYLVER_RECORDER_REQUIRE_LIBAV");
    println!("cargo::rerun-if-changed=c/libav_shim.c");
    println!("cargo::rerun-if-changed=c/libav_shim.h");

    let require_libav = std::env::var("KYLVER_RECORDER_REQUIRE_LIBAV").as_deref() == Ok("1");

    let mut probed = Vec::with_capacity(LIBAV_DEPS.len());
    for lib in LIBAV_DEPS {
        match pkg_config::Config::new().cargo_metadata(false).probe(lib) {
            Ok(info) => probed.push(info),
            Err(err) => {
                if require_libav {
                    panic!(
                        "KYLVER_RECORDER_REQUIRE_LIBAV=1 is set, but pkg-config failed to find {lib}: {err}"
                    );
                }
                println!(
                    "cargo::warning=libav development package {lib} not found ({err}); building kylver-recorder with mock backend"
                );
                return;
            }
        }
    }

    let mut include_paths: Vec<PathBuf> = Vec::new();
    for info in &probed {
        for path in &info.include_paths {
            if !include_paths.contains(path) {
                include_paths.push(path.clone());
            }
        }
    }

    cc::Build::new()
        .file("c/libav_shim.c")
        .include("c")
        .includes(&include_paths)
        .std("c11")
        .flag_if_supported("-Wall")
        .flag_if_supported("-Wextra")
        .compile("kylver_libav_shim");

    for lib in LIBAV_DEPS {
        let _ = pkg_config::Config::new()
            .cargo_metadata(true)
            .probe(lib)
            .expect("previously probed libav package must remain available");
    }

    println!("cargo::rustc-cfg=has_libav");
}
