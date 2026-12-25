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

// What the boot check looks for: a first frame, here one triangle, or a panic instead of it.

#[wasm_bindgen(inline_js = r##"
export function triangle() {
  const canvas = document.body.appendChild(document.createElement("canvas"));
  const gl = canvas.getContext("webgl2");
  const program = gl.createProgram();
  for (const [type, source] of [
    [gl.VERTEX_SHADER, "void main() { gl_Position = vec4(gl_VertexID % 2, gl_VertexID / 2, 0, 1); }"],
    [gl.FRAGMENT_SHADER, "precision lowp float; out vec4 c; void main() { c = vec4(1); }"],
  ]) {
    const shader = gl.createShader(type);
    gl.shaderSource(shader, "#version 300 es\n" + source);
    gl.compileShader(shader);
    gl.attachShader(program, shader);
  }
  gl.linkProgram(program);
  gl.useProgram(program);
  gl.drawArrays(gl.TRIANGLES, 0, 3);
  if (gl.getError()) throw new Error("the triangle was not drawn");
}
"##)]
extern "C" {
    fn triangle();
}

#[cfg(feature = "panics")]
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = console)]
    fn error(message: &str);
}

#[wasm_bindgen(start)]
pub fn start() {
    #[cfg(feature = "panics")]
    {
        std::panic::set_hook(Box::new(|info| error(&info.to_string())));
        panic!("this fixture panics at start");
    }
    #[cfg(not(feature = "panics"))]
    triangle();
}
