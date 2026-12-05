fn main() {
    println!("cargo:rerun-if-changed=src/libraw_shim.c");

    cc::Build::new()
        .file("src/libraw_shim.c")
        .include("/usr/include/libraw")
        .opt_level(3)
        .compile("rafaga_libraw_shim");

    println!("cargo:rustc-link-lib=raw_r");
}
