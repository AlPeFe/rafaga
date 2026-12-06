fn main() {
    println!("cargo:rerun-if-changed=src/native_decoders.c");

    cc::Build::new()
        .file("src/native_decoders.c")
        .include("/usr/include/libraw")
        .opt_level(3)
        .compile("rafaga_native_decoders");

    println!("cargo:rustc-link-lib=raw_r");
    println!("cargo:rustc-link-lib=jpeg");
}
