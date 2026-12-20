use wasm_bindgen::prelude::wasm_bindgen;

#[wasm_bindgen]
pub fn add(a: u32, b: u32) -> u32 {
    a + b
}

// The rest makes the module use what `wasm-opt` has to be told to allow (`WASM_OPT_FEATURES` in src/build.rs):
// a sign extension, a saturating float conversion and a bulk copy. wasm-bindgen adds the reference types.

#[wasm_bindgen]
pub fn low_byte(a: i32) -> i32 {
    i32::from(a as i8)
}

#[wasm_bindgen]
pub fn whole(a: f32) -> i32 {
    a as i32
}

#[wasm_bindgen]
pub fn copy(bytes: &[u8]) -> Vec<u8> {
    bytes.to_vec()
}
