// Runs in the page before its own scripts, and says through the binding `runeWebBuildFrame` that a first frame was
// drawn, and with what. A frame is a draw (or a blit; a clear alone is not one) into a canvas that is in the page:
// what WebGL2 draws while no framebuffer of the page's is bound, or what WebGPU submits after it took a canvas's texture.
// A draw the browser refused is none. It returns like any other, so the browser is asked for its error each time.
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
  /// Puts `around(self, call)` in the place of a method; `call()` is the method itself.
  const wrap = (type, name, around) => {
    const original = type?.prototype[name];
    if (!original) return;
    type.prototype[name] = function (...args) {
      return around(this, () => original.apply(this, args));
    };
    undo.push(() => (type.prototype[name] = original));
  };
  const shown = (canvas) => canvas instanceof HTMLCanvasElement && canvas.isConnected;

  const WebGL2 = globalThis.WebGL2RenderingContext;
  if (WebGL2) {
    // Asking WebGL2 for its errors clears them, so what was asked here is kept for the app's own `getError`. That one
    // stays in place after the first frame: the app may ask later.
    const getError = WebGL2.prototype.getError;
    const kept = new WeakMap();
    const refused = (gl) => {
      const errors = kept.get(gl) ?? new Set();
      kept.set(gl, errors);
      let any = false;
      for (let error; (error = getError.call(gl)) !== gl.NO_ERROR; any = true) errors.add(error);
      return any;
    };
    WebGL2.prototype.getError = function () {
      if (!kept.get(this)?.size) return getError.call(this);
      refused(this);
      const [error] = kept.get(this);
      kept.get(this).delete(error);
      return error;
    };
    for (const name of ["drawArrays", "drawArraysInstanced", "drawElements", "drawElementsInstanced", "drawRangeElements", "blitFramebuffer"]) {
      wrap(WebGL2, name, (gl, draw) => {
        const counts = shown(gl.canvas) && !gl.isContextLost() && gl.getParameter(gl.DRAW_FRAMEBUFFER_BINDING) === null;
        if (counts) refused(gl); // Errors from before this draw are not its own.
        const result = draw();
        if (counts && !refused(gl)) drawn("webgl2");
        return result;
      });
    }
  }

  // A queue doesn't tell its device, which is what has the errors.
  const devices = new WeakMap();
  const queue = globalThis.GPUDevice && Object.getOwnPropertyDescriptor(GPUDevice.prototype, "queue");
  if (queue) {
    const get = function () {
      const its = queue.get.call(this);
      devices.set(its, this);
      return its;
    };
    Object.defineProperty(GPUDevice.prototype, "queue", { ...queue, get });
    undo.push(() => Object.defineProperty(GPUDevice.prototype, "queue", queue));
  }
  const judge = async (device, answer) => {
    const error = await answer;
    if (error) {
      // The app is told, as it would have been without the scope around its submit.
      const event = new GPUUncapturedErrorEvent("uncapturederror", { error, cancelable: true });
      if (device.dispatchEvent(event)) console.error(`WebGPU refused a submit: ${error.message}`);
    } else if (!(await Promise.race([device.lost, null]))) {
      drawn("webgpu");
    }
  };
  let taken = false;
  wrap(globalThis.GPUCanvasContext, "getCurrentTexture", (context, take) => {
    const texture = take();
    taken ||= shown(context.canvas);
    return texture;
  });
  wrap(globalThis.GPUQueue, "submit", (its, submit) => {
    const device = devices.get(its);
    if (!taken || !device) return submit();
    taken = false;
    let answer;
    device.pushErrorScope("validation");
    try {
      submit();
    } finally {
      // Of a device that is lost there may be no answer: then there was no frame either.
      answer = device.popErrorScope();
      answer.catch(() => {});
    }
    judge(device, answer).catch(() => {});
  });
})();
