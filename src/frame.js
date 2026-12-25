// Runs in the page before its own scripts, and says through the binding `runeWebBuildFrame` that a first frame was
// drawn, and with what. A frame is a draw (or a blit; a clear alone is not one) into a canvas that is in the page:
// what WebGL2 draws while no framebuffer of the page's is bound, or what WebGPU submits after it took a canvas's texture.
(() => {
  const undo = [];
  let seen = false;
  const drawn = (api) => {
    if (seen) return;
    seen = true;
    for (const put of undo) put();
    // A frame is shown after its callbacks have run, so the second callback from here comes after it. A panic in
    // between is told first.
    requestAnimationFrame(() => requestAnimationFrame(() => globalThis.runeWebBuildFrame(api)));
  };
  const after = (type, names, look) => {
    for (const name of names) {
      const original = type?.prototype[name];
      if (!original) continue;
      type.prototype[name] = function (...args) {
        const result = original.apply(this, args);
        look(this);
        return result;
      };
      undo.push(() => (type.prototype[name] = original));
    }
  };
  const shown = (canvas) => canvas instanceof HTMLCanvasElement && canvas.isConnected;

  const draws = ["drawArrays", "drawArraysInstanced", "drawElements", "drawElementsInstanced", "drawRangeElements", "blitFramebuffer"];
  after(globalThis.WebGL2RenderingContext, draws, (gl) => {
    if (shown(gl.canvas) && !gl.isContextLost() && gl.getParameter(gl.DRAW_FRAMEBUFFER_BINDING) === null) drawn("webgl2");
  });

  let taken = false;
  after(globalThis.GPUCanvasContext, ["getCurrentTexture"], (context) => (taken ||= shown(context.canvas)));
  after(globalThis.GPUQueue, ["submit"], () => taken && drawn("webgpu"));
})();
