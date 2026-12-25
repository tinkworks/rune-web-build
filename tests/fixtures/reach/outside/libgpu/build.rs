//! Reads two files and tells cargo of none, so cargo watches the package's whole folder. The test makes `linked`, a link
//! to `shared/linked`.
use std::{env, fs, path::Path};

fn main() {
    let text = ["data.txt", "linked/deep.txt"].map(|file| fs::read_to_string(file).expect("read a file")).concat();
    fs::write(Path::new(&env::var("OUT_DIR").expect("OUT_DIR")).join("generated.txt"), text).expect("write");
}
