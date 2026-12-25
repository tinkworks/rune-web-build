//! Reads a file and a folder outside the package, and a variable, and tells cargo of each.
use std::{env, fs, path::Path};

fn main() {
    println!("cargo::rerun-if-changed=../shared/listed.txt");
    println!("cargo::rerun-if-changed=../shared/watched");
    println!("cargo::rerun-if-env-changed=TWEAK");
    let mut text = fs::read_to_string("../shared/listed.txt").expect("read a file");
    for entry in fs::read_dir("../shared/watched").expect("read a folder") {
        text += &fs::read_to_string(entry.expect("entry").path()).expect("read a file in it");
    }
    text += &env::var("TWEAK").unwrap_or_default();
    fs::write(Path::new(&env::var("OUT_DIR").expect("OUT_DIR")).join("generated.txt"), text).expect("write");
}
