use wasm_bindgen::prelude::wasm_bindgen;

/// A file outside the package's folder, one in it, and a variable of whoever builds.
#[wasm_bindgen]
pub fn greeting() -> String {
    format!("{}{}{:?}{}", include_str!("../../shared/included.txt"), include_str!("words.txt"), option_env!("GREETING"), dep::generated())
}

#[cfg(feature = "gpu")]
#[wasm_bindgen]
pub fn gpu() -> String {
    libgpu::generated().to_string()
}
