// SPDX-FileCopyrightText: 2026 Abyssinian Systems
// SPDX-License-Identifier: GPL-3.0-or-later

//! Generates the bindings and links the engines that `build-engines` installed. `ENGINES` is its
//! work directory.

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=ENGINES");
    println!("cargo:rerun-if-changed=wrapper.h");
    let prefix = PathBuf::from(std::env::var("ENGINES").expect("set ENGINES to the build-engines work directory")).join("prefix");
    let mut path = prefix.join("lib/pkgconfig").into_os_string();
    if let Some(rest) = std::env::var_os("PKG_CONFIG_PATH") {
        path.push(if cfg!(windows) { ";" } else { ":" });
        path.push(rest);
    }
    // SAFETY: the build script has one thread.
    unsafe { std::env::set_var("PKG_CONFIG_PATH", path) };

    let mut builder = bindgen::Builder::default()
        .header("wrapper.h")
        .allowlist_function("(gegl|babl|mypaint)_.*|g_object_.*|g_type_.*|g_param_spec_.*|g_value_.*|g_bytes_.*|g_free|g_log_set_.*")
        .allowlist_type("(Gegl|MyPaint|MYPAINT).*")
        .allowlist_var("(GEGL|MYPAINT|G_TYPE|G_PARAM)_.*")
        .prepend_enum_name(false)
        .layout_tests(false)
        // Types bindgen gets wrong on some libc versions, and which nothing here uses.
        .blocklist_function(".*(printf|valist|_va_).*");
    // A libclang from LLVM's own installer defaults to MSVC, and MinGW's headers then drop every attribute.
    if cfg!(all(windows, target_env = "gnu")) {
        builder = builder.clang_arg("--target=x86_64-w64-windows-gnu");
    }
    for lib in ["gegl-0.4", "libmypaint"] {
        for include in pkg_config::probe_library(lib).unwrap().include_paths {
            builder = builder.clang_arg(format!("-I{}", include.display()));
        }
    }
    // An RPATH, unlike a RUNPATH, also finds babl for libgegl.
    if cfg!(target_os = "linux") {
        println!("cargo:rustc-link-arg=-Wl,--disable-new-dtags");
    }
    if !cfg!(windows) {
        println!("cargo:rustc-link-arg=-Wl,-rpath,{}", prefix.join("lib").display());
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("bindings.rs");
    builder.generate().unwrap().write_to_file(out).unwrap();
}
