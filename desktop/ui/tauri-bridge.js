(function () {
  'use strict';

  const TAURI = window.__TAURI__;
  if (!TAURI || !TAURI.core || typeof TAURI.core.invoke !== 'function') {
    return;
  }

  const invoke = TAURI.core.invoke;
  const dialog = TAURI.dialog;
  const opener = TAURI.opener;

  // Ensure EVERY MapLibre v4.7+ WebGL2 canvas preserves its drawing buffer for export capture
  (function patchMapLibrePreserveBuffer() {
    if (!window.maplibregl || typeof window.maplibregl.Map !== 'function' || window.maplibregl.__pbPatched) return;
    const OrigMap = window.maplibregl.Map;
    class PreservedMap extends OrigMap {
      constructor(opts) {
        const o = { ...(opts || {}) };
        o.preserveDrawingBuffer = true;
        o.fadeDuration = 0;
        o.canvasContextAttributes = { ...(o.canvasContextAttributes || {}), preserveDrawingBuffer: true };
        const origGetCtx = HTMLCanvasElement.prototype.getContext;
        HTMLCanvasElement.prototype.getContext = function (type, attrs) {
          if (type === 'webgl2' || type === 'webgl' || type === 'experimental-webgl') {
            attrs = { ...(attrs || {}), preserveDrawingBuffer: true };
          }
          return origGetCtx.call(this, type, attrs);
        };
        try {
          super(o);
        } finally {
          HTMLCanvasElement.prototype.getContext = origGetCtx;
        }
      }
    }
    window.maplibregl.Map = PreservedMap;
    window.maplibregl.__pbPatched = true;
  })();

  function resetMapsWithoutPreserveBuffer() {
    if (typeof els === 'undefined' || typeof els.values !== 'function') return;
    let reset = false;
    for (const e of els.values()) {
      if (e.map) {
        const cv = e.map.getCanvas && e.map.getCanvas();
        const gl = cv && (cv.getContext('webgl2') || cv.getContext('webgl'));
        const ok = gl && gl.getContextAttributes && gl.getContextAttributes().preserveDrawingBuffer;
        if (!ok) {
          try { e.map.remove(); } catch (x) {} e.map = null;
          if (e.cv) { e.cv.remove(); e.cv = null; } e._w = 0; reset = true;
        }
      }
      if (e.map3d) {
        const cv = e.map3d.getCanvas && e.map3d.getCanvas();
        const gl = cv && (cv.getContext('webgl2') || cv.getContext('webgl'));
        const ok = gl && gl.getContextAttributes && gl.getContextAttributes().preserveDrawingBuffer;
        if (!ok) {
          try { e.map3d.remove(); } catch (x) {} e.map3d = null;
          if (e.cam) { e.cam.remove(); e.cam = null; } e._pw = 0; reset = true;
        }
      }
    }
    if (reset && typeof touch === 'function') touch(false);
  }
  resetMapsWithoutPreserveBuffer();

  const COMP_LS = 'telemetry-compute-v1';
  let sysInfo = null;
  let compPref = { profile: 'auto', customThreads: null, forceGpu: null };
  try {
    const saved = JSON.parse(localStorage.getItem(COMP_LS) || 'null');
    if (saved && typeof saved === 'object') compPref = { ...compPref, ...saved };
  } catch (e) {}

  function saveCompPref() {
    try { localStorage.setItem(COMP_LS, JSON.stringify(compPref)); } catch (e) {}
  }

  invoke('get_system_compute_info')
    .then((info) => {
      sysInfo = info;
      if (!compPref.profile) compPref.profile = info.bestProfileId || 'auto';
      if (typeof renderInspector === 'function' && !selW()) renderInspector();
    })
    .catch((err) => console.warn('Compute probe failed:', err));

  function computeBadgeText() {
    if (!sysInfo) return 'Detecting CPU & GPU…';
    const gpuTxt = sysInfo.gpu && sysInfo.gpu.isHardware
      ? `${sysInfo.gpu.name} (${sysInfo.gpu.backend})`
      : 'CPU Compute';
    return `${gpuTxt} · ${sysInfo.logicalThreads} threads`;
  }

  function renderComputeControlsHTML(prefix) {
    if (!sysInfo) return '<div class="info">Detecting system CPU, GPU, and hardware video encoders…</div>';
    const opts = sysInfo.presets
      .map((p) => `<option value="${esc(p.id)}"${compPref.profile === p.id ? ' selected' : ''}>${esc(p.label)}</option>`)
      .join('');
    const curPreset = sysInfo.presets.find((p) => p.id === compPref.profile) || sysInfo.presets[0];
    const effThreads = compPref.customThreads || curPreset.threads;
    const effGpu = compPref.forceGpu != null ? compPref.forceGpu : curPreset.useGpu;
    const hasHwGpu = !!(sysInfo.gpu && sysInfo.gpu.isHardware);

    return `
      <dl class="stat">
        <dt>CPU</dt><dd title="${esc(sysInfo.cpuBrand)}">${esc(sysInfo.cpuBrand.slice(0, 28))}</dd>
        <dt>Threads</dt><dd>${sysInfo.physicalCores} cores / ${sysInfo.logicalThreads} threads</dd>
        <dt>GPU</dt><dd>${sysInfo.gpu ? esc(sysInfo.gpu.name + ' (' + sysInfo.gpu.backend + ')') : 'None'}</dd>
        <dt>Encoder</dt><dd>${esc(sysInfo.bestEncoderLabel)}</dd>
      </dl>
      <label class="row"><span>Compute power</span><select id="${prefix}CompProf">${opts}</select></label>
      <label class="row"><span>CPU threads</span><input type="range" id="${prefix}CompThr" min="1" max="${sysInfo.logicalThreads}" step="1" value="${effThreads}"><output id="${prefix}CompThrOut">${effThreads}</output></label>
      ${hasHwGpu ? `<label class="row tg"><span>GPU acceleration</span><span class="sw"><input type="checkbox" id="${prefix}CompGpu"${effGpu ? ' checked' : ''}><i></i></span></label>` : ''}
      <div class="info" style="margin-top:6px">Auto selects the fastest GPU + multi-core CPU configuration for your PC.</div>
    `;
  }

  function bindComputeControls(root, prefix) {
    const profEl = root.querySelector(`#${prefix}CompProf`);
    const thrEl = root.querySelector(`#${prefix}CompThr`);
    const thrOut = root.querySelector(`#${prefix}CompThrOut`);
    const gpuEl = root.querySelector(`#${prefix}CompGpu`);
    if (!profEl) return;

    profEl.addEventListener('change', () => {
      compPref.profile = profEl.value;
      compPref.customThreads = null;
      compPref.forceGpu = null;
      const pr = sysInfo && sysInfo.presets.find((p) => p.id === compPref.profile);
      if (pr && thrEl && thrOut) { thrEl.value = pr.threads; thrOut.textContent = pr.threads; }
      if (pr && gpuEl) gpuEl.checked = !!pr.useGpu;
      saveCompPref();
    });
    if (thrEl && thrOut) {
      thrEl.addEventListener('input', () => {
        const v = parseInt(thrEl.value, 10) || 1;
        thrOut.textContent = v;
        compPref.customThreads = v;
        saveCompPref();
      });
    }
    if (gpuEl) {
      gpuEl.addEventListener('change', () => {
        compPref.forceGpu = !!gpuEl.checked;
        saveCompPref();
      });
    }
  }

  const prevInspector = window.inspectorHTML;
  window.inspectorHTML = function () {
    const h = prevInspector();
    if (typeof selW === 'function' && selW()) return h;
    return h + `<details class="sec" id="compSec"><summary>Compute &amp; Hardware</summary><div class="sb" id="compBody">${renderComputeControlsHTML('insp')}</div></details>`;
  };
  const inspEl = document.getElementById('insp');
  if (inspEl) {
    new MutationObserver(() => {
      const body = document.getElementById('compBody');
      if (body) bindComputeControls(body, 'insp');
    }).observe(inspEl, { childList: true });
  }

  // Utilities
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const rateLabel = (r) => (Number.isInteger(r) ? r : +r.toFixed(2)) + '×';
  const clockFmt = (s) => {
    s = Math.max(0, Math.round(s));
    const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60);
    return (h ? h + ':' + String(m).padStart(2, '0') : m) + ':' + String(s % 60).padStart(2, '0');
  };
  const b64Encode = (buf) => {
    const b = new Uint8Array(buf); let s = '';
    for (let i = 0; i < b.length; i += 0x8000) s += String.fromCharCode.apply(null, b.subarray(i, i + 0x8000));
    return btoa(s);
  };

  // Per-font @font-face cache (fetched once per export, NOT embedded repeatedly)
  async function loadFontMap() {
    const map = new Map();
    try {
      const used = new Set(S.widgets.map((w) => (FONTS[w.p.font] ? w.p.font : 'Inter')));
      const link = document.querySelector('link[href*="fonts.googleapis.com/css2"]');
      if (!link) return map;
      const css = await (await fetch(link.href)).text();
      const re = /\/\*\s*([\w-]+)\s*\*\/\s*@font-face\s*\{([^}]*)\}/g;
      const groups = new Map();
      let m;
      while ((m = re.exec(css))) {
        if (m[1] !== 'latin') continue;
        const b = m[2], fam = (/font-family:\s*'?([^';]+)'?/.exec(b) || [])[1];
        if (!fam || !used.has(fam.trim())) continue;
        const wt = (/font-weight:\s*([^;]+)/.exec(b) || [, '400'])[1].trim().split(/\s+/).map(Number);
        const url = (/url\(([^)]+)\)/.exec(b) || [])[1];
        if (!url) continue;
        const key = fam.trim() + '|' + url;
        const g = groups.get(key) || { fam: fam.trim(), url: url.replace(/['"]/g, ''), min: 1e4, max: 0 };
        g.min = Math.min(g.min, ...wt); g.max = Math.max(g.max, ...wt);
        groups.set(key, g);
      }
      await Promise.all([...groups.values()].map(async (g) => {
        try {
          const buf = await (await fetch(g.url)).arrayBuffer();
          const rule = `@font-face{font-family:'${g.fam}';font-style:normal;font-weight:${g.min} ${g.max};src:url(data:font/woff2;base64,${b64Encode(buf)}) format('woff2')}\n`;
          map.set(g.fam, (map.get(g.fam) || '') + rule);
        } catch (e) {}
      }));
    } catch (e) {}
    return map;
  }

  function loadSvgImage(svgText, fallbackSvgText) {
    const loadOne = (txt) => new Promise((res, rej) => {
      const blob = new Blob([txt], { type: 'image/svg+xml;charset=utf-8' });
      const url = URL.createObjectURL(blob);
      const im = new Image();
      im.onload = () => { URL.revokeObjectURL(url); res(im); };
      im.onerror = (err) => { URL.revokeObjectURL(url); rej(err); };
      im.src = url;
    });
    return loadOne(svgText).catch((err) => {
      if (fallbackSvgText && fallbackSvgText !== svgText) return loadOne(fallbackSvgText);
      throw err;
    });
  }

  function roundRectPath(ctx, x, y, w, h, r) {
    r = Math.max(0, Math.min(r, w / 2, h / 2));
    ctx.beginPath();
    if (ctx.roundRect) {
      ctx.roundRect(x, y, w, h, r);
    } else {
      ctx.moveTo(x + r, y);
      ctx.arcTo(x + w, y, x + w, y + h, r);
      ctx.arcTo(x + w, y + h, x, y + h, r);
      ctx.arcTo(x, y + h, x, y, r);
      ctx.arcTo(x, y, x + w, y, r);
      ctx.closePath();
    }
  }

  function hexToRgba(hex, a) {
    const m = /^#?([0-9a-f]{6})$/i.exec(hex || '');
    if (!m) return `rgba(0,0,0,${a})`;
    const n = parseInt(m[1], 16);
    return `rgba(${n >> 16},${(n >> 8) & 255},${n & 255},${a})`;
  }

  // WebGL2 3D Perspective Projector for map_3d (matching VS/FS precision + mipmaps + 2D fallback)
  function createCam3dProjector() {
    const planeCv = document.createElement('canvas');

    async function preparePlane(C, map3dCanvas) {
      if (planeCv.width !== C.PW || planeCv.height !== C.PH) {
        planeCv.width = C.PW; planeCv.height = C.PH;
      }
      const pCtx = planeCv.getContext('2d');
      pCtx.clearRect(0, 0, C.PW, C.PH);
      if (C.tiles) {
        if (map3dCanvas && map3dCanvas.width > 0 && map3dCanvas.height > 0) {
          pCtx.save();
          pCtx.filter = (C.fx && FX[C.fx]) || 'none';
          pCtx.drawImage(map3dCanvas, 0, 0, C.PW, C.PH);
          pCtx.restore();
        } else {
          pCtx.fillStyle = '#11151c';
          pCtx.fillRect(0, 0, C.PW, C.PH);
        }
      }
      if (C.svg) {
        const svgImg = await loadSvgImage(C.svg);
        pCtx.drawImage(svgImg, 0, 0, C.PW, C.PH);
      }
      return planeCv;
    }

    function makeProject2d() {
      const rotCv = document.createElement('canvas');
      const outCv = document.createElement('canvas');
      return async function project2d(w, C, map3dCanvas) {
        await preparePlane(C, map3dCanvas);
        if (outCv.width !== w.w || outCv.height !== w.h) { outCv.width = w.w; outCv.height = w.h; }
        if (rotCv.width !== C.PW || rotCv.height !== C.PH) { rotCv.width = C.PW; rotCv.height = C.PH; }
        const rCtx = rotCv.getContext('2d');
        rCtx.clearRect(0, 0, C.PW, C.PH);
        rCtx.save();
        rCtx.translate(C.PW * 0.5, C.PH * 0.5);
        rCtx.rotate((-C.bearing * Math.PI) / 180);
        rCtx.drawImage(planeCv, -C.PW * 0.5, -C.PH * 0.5);
        rCtx.restore();

        const oCtx = outCv.getContext('2d');
        oCtx.clearRect(0, 0, w.w, w.h);
        const rx = (C.pitch * Math.PI) / 180, cx = Math.cos(rx), sx = Math.sin(rx);
        for (let sy = 0; sy < C.PH; sy += 2) {
          const y1 = sy - C.PH * 0.5;
          const y2 = y1 * cx + C.dy;
          const z2 = y1 * sx;
          if (z2 >= C.persp * 0.96) continue;
          const sc = C.persp / (C.persp - z2);
          const dy = w.h * 0.5 + y2 * sc;
          if (dy < -4 || dy > w.h + 4) continue;
          const fadeA = C.fade > 0 ? Math.max(0, Math.min(1, dy / (w.h * (C.fade * 0.01)))) : 1;
          oCtx.globalAlpha = fadeA;
          const dw = C.PW * sc;
          const dh = Math.max(1.5, 2 * cx * sc);
          oCtx.drawImage(rotCv, 0, sy, C.PW, 2, w.w * 0.5 - dw * 0.5, dy, dw, dh);
        }
        oCtx.globalAlpha = 1;
        return outCv;
      };
    }

    const glCv = document.createElement('canvas');
    const gl = glCv.getContext('webgl2', {
      alpha: true,
      premultipliedAlpha: true,
      antialias: true,
      preserveDrawingBuffer: true,
    });
    if (!gl) return makeProject2d();

    const vs = `#version 300 es
      precision highp float;
      in vec2 a_pos;
      in vec2 a_uv;
      uniform float u_w;
      uniform float u_h;
      uniform float u_pw;
      uniform float u_ph;
      uniform float u_persp;
      uniform float u_dy;
      uniform float u_pitch;
      uniform float u_bearing;
      out vec2 v_uv;
      void main() {
        float x = a_pos.x * (u_pw * 0.5);
        float y = a_pos.y * (u_ph * 0.5);
        float rz = -u_bearing * 0.017453292519943295;
        float cz = cos(rz), sz = sin(rz);
        float x1 = x * cz - y * sz;
        float y1 = x * sz + y * cz;
        float rx = u_pitch * 0.017453292519943295;
        float cx = cos(rx), sx = sin(rx);
        float y2 = y1 * cx + u_dy;
        float z2 = y1 * sx;
        float wc = (u_persp - z2) / u_persp;
        float nx = x1 / (u_w * 0.5);
        float ny = -y2 / (u_h * 0.5);
        gl_Position = vec4(nx, ny, 0.0, wc);
        v_uv = a_uv;
      }`;
    const fs = `#version 300 es
      precision highp float;
      in vec2 v_uv;
      uniform sampler2D u_tex;
      uniform float u_h;
      uniform float u_fade;
      out vec4 fragColor;
      void main() {
        vec4 col = texture(u_tex, v_uv);
        if (u_fade > 0.0) {
          float topFrac = 1.0 - (gl_FragCoord.y / u_h);
          col *= clamp(topFrac / (u_fade * 0.01), 0.0, 1.0);
        }
        fragColor = col;
      }`;

    const compile = (type, src) => {
      const sh = gl.createShader(type);
      gl.shaderSource(sh, src);
      gl.compileShader(sh);
      if (!gl.getShaderParameter(sh, gl.COMPILE_STATUS)) {
        console.warn('cam3d shader compile error:', gl.getShaderInfoLog(sh));
        gl.deleteShader(sh);
        return null;
      }
      return sh;
    };
    const vsh = compile(gl.VERTEX_SHADER, vs);
    const fsh = compile(gl.FRAGMENT_SHADER, fs);
    if (!vsh || !fsh) return makeProject2d();

    const prog = gl.createProgram();
    gl.attachShader(prog, vsh);
    gl.attachShader(prog, fsh);
    gl.linkProgram(prog);
    if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) {
      console.warn('cam3d program link error:', gl.getProgramInfoLog(prog));
      gl.deleteProgram(prog);
      return makeProject2d();
    }
    gl.useProgram(prog);

    const SEG = 32;
    const verts = [];
    for (let iy = 0; iy < SEG; iy++) {
      const y0 = -1 + (2 * iy) / SEG, y1 = -1 + (2 * (iy + 1)) / SEG;
      const v0 = iy / SEG, v1 = (iy + 1) / SEG;
      for (let ix = 0; ix < SEG; ix++) {
        const x0 = -1 + (2 * ix) / SEG, x1 = -1 + (2 * (ix + 1)) / SEG;
        const u0 = ix / SEG, u1 = (ix + 1) / SEG;
        verts.push(x0, y0, u0, v0, x1, y0, u1, v0, x0, y1, u0, v1, x0, y1, u0, v1, x1, y0, u1, v0, x1, y1, u1, v1);
      }
    }
    const vertCount = verts.length / 4;
    const buf = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, buf);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array(verts), gl.STATIC_DRAW);

    const aPos = gl.getAttribLocation(prog, 'a_pos');
    const aUv = gl.getAttribLocation(prog, 'a_uv');
    gl.enableVertexAttribArray(aPos);
    gl.vertexAttribPointer(aPos, 2, gl.FLOAT, false, 16, 0);
    gl.enableVertexAttribArray(aUv);
    gl.vertexAttribPointer(aUv, 2, gl.FLOAT, false, 16, 8);

    const tex = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, tex);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR_MIPMAP_LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    const anisoExt = gl.getExtension('EXT_texture_filter_anisotropic') || gl.getExtension('WEBKIT_EXT_texture_filter_anisotropic');
    if (anisoExt) {
      const maxA = gl.getParameter(anisoExt.MAX_TEXTURE_MAX_ANISOTROPY_EXT) || 4;
      gl.texParameterf(gl.TEXTURE_2D, anisoExt.TEXTURE_MAX_ANISOTROPY_EXT, Math.max(1, Math.min(16, maxA)));
    }

    const loc = (n) => gl.getUniformLocation(prog, n);
    const fallback2d = makeProject2d();

    return async function project(w, C, map3dCanvas) {
      if (gl.isContextLost()) return fallback2d(w, C, map3dCanvas);
      await preparePlane(C, map3dCanvas);
      if (glCv.width !== w.w || glCv.height !== w.h) {
        glCv.width = w.w; glCv.height = w.h;
      }

      gl.viewport(0, 0, w.w, w.h);
      gl.clearColor(0, 0, 0, 0);
      gl.clear(gl.COLOR_BUFFER_BIT);
      gl.enable(gl.BLEND);
      gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);

      gl.useProgram(prog);
      gl.bindTexture(gl.TEXTURE_2D, tex);
      gl.pixelStorei(gl.UNPACK_PREMULTIPLY_ALPHA_WEBGL, true);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, planeCv);
      gl.generateMipmap(gl.TEXTURE_2D);

      gl.uniform1f(loc('u_w'), w.w);
      gl.uniform1f(loc('u_h'), w.h);
      gl.uniform1f(loc('u_pw'), C.PW);
      gl.uniform1f(loc('u_ph'), C.PH);
      gl.uniform1f(loc('u_persp'), C.persp);
      gl.uniform1f(loc('u_dy'), C.dy);
      gl.uniform1f(loc('u_pitch'), C.pitch);
      gl.uniform1f(loc('u_bearing'), C.bearing);
      gl.uniform1f(loc('u_fade'), C.fade || 0);
      gl.drawArrays(gl.TRIANGLES, 0, vertCount);
      return glCv;
    };
  }

  // MapLibre & geocode helpers
  function liveMaps() {
    const a = [];
    for (const e of els.values()) { if (e.map) a.push(e.map); if (e.map3d) a.push(e.map3d); }
    return a;
  }
  async function waitMap(m, limit = 15000) {
    try { m.triggerRepaint(); } catch (e) {}
    const t0 = performance.now();
    for (;;) {
      let ok = true;
      try {
        const stOk = typeof m.isStyleLoaded === 'function' ? m.isStyleLoaded() : true;
        ok = stOk && m.loaded() && m.areTilesLoaded();
      } catch (e) {}
      if (ok || performance.now() - t0 > limit || desktopExp.cancel) return;
      await sleep(25);
    }
  }
  const mapSnapCache = new WeakMap();
  function snapMapSync(m) {
    const src = m.getCanvas();
    if (!src || src.width <= 0 || src.height <= 0) return mapSnapCache.get(m) || null;
    let dst = mapSnapCache.get(m);
    if (!dst) { dst = document.createElement('canvas'); mapSnapCache.set(m, dst); }
    if (dst.width !== src.width || dst.height !== src.height) {
      dst.width = src.width; dst.height = src.height;
    }
    dst.getContext('2d').drawImage(src, 0, 0);
    return dst;
  }
  function syncMapRender(m) {
    return new Promise((res) => {
      let done = false;
      const fin = (captured) => {
        if (!done) {
          done = true;
          if (captured || !mapSnapCache.get(m)) {
            try { snapMapSync(m); } catch (e) {}
          }
          res();
        }
      };
      m.once('render', () => fin(true));
      try { m.triggerRepaint(); } catch (e) { fin(false); }
      setTimeout(() => fin(true), 1500);
    });
  }

  const geo = { pending: null, lastReq: 0, dead: false, orig: null };
  function geoHook() {
    geo.orig = window.geoLookup;
    window.geoLookup = (lat, lon) => {
      const key = geoKey(lat, lon);
      if (GEO.cache.has(key)) return GEO.cache.get(key);
      if (!geo.dead) geo.pending = { lat, lon, key };
      return null;
    };
  }
  function geoUnhook() { if (geo.orig) window.geoLookup = geo.orig; geo.orig = null; }
  async function geoResolve() {
    const p = geo.pending; geo.pending = null;
    if (!p || geo.dead) return false;
    const wait = 1100 - (performance.now() - geo.lastReq);
    if (wait > 0) await sleep(wait);
    geo.lastReq = performance.now();
    try {
      const ac = new AbortController(), to = setTimeout(() => ac.abort(), 5000);
      const r = await fetch(`https://nominatim.openstreetmap.org/reverse?format=jsonv2&lat=${p.lat}&lon=${p.lon}&zoom=17&addressdetails=1`, { headers: { 'Accept-Language': 'en' }, signal: ac.signal });
      clearTimeout(to); if (!r.ok) throw 0;
      const j = await r.json(), a = j.address || {};
      const road = a.road || a.pedestrian || a.cycleway || a.footway || a.path || a.residential || (j.name || '');
      const area = a.city || a.town || a.village || a.suburb || a.county || a.state || '';
      GEO.ok = true; GEO.cache.set(p.key, { road, area }); return true;
    } catch (e) { geo.dead = true; GEO.ok = false; return true; }
  }

  function seekVideo(v, t) {
    return new Promise((res) => {
      const target = Math.max(0, t - S.settings.offset);
      let done = false;
      const fin = () => { if (!done) { done = true; v.removeEventListener('seeked', fin); res(); } };
      v.addEventListener('seeked', fin);
      v.currentTime = Math.min(target, v.duration || target);
      setTimeout(fin, 3000);
    });
  }

  const XM = document.getElementById('xmodal');
  const XT = document.getElementById('xtitle');
  const XB = document.getElementById('xbody');
  const desktopExp = { running: false, cancel: false, sessionId: null };
  function closeX() { XM.hidden = true; }

  function progressUI(msg, frac, sub) {
    XB.innerHTML = `<div class="xmsg">${esc(msg)}</div><div class="xbar"><i style="width:${Math.round(frac * 100)}%"></i></div><div class="xsub">${esc(sub || '')}</div><div class="btns" style="margin-top:14px"><button class="ib line" id="xcancel">Cancel</button></div>`;
    document.getElementById('xcancel').onclick = () => {
      desktopExp.cancel = true;
      const btn = document.getElementById('xcancel');
      if (btn) { btn.disabled = true; btn.textContent = 'Cancelling…'; }
      if (desktopExp.sessionId) invoke('cancel_export_session', { sessionId: desktopExp.sessionId }).catch(() => {});
    };
  }

  function planExport(fps) {
    const rate = S.rate, dur = track.dur;
    const N = Math.ceil((dur * fps) / rate - 1e-9) + 1;
    return { rate, dur, N, outDur: N / fps };
  }

  // Shared exact-screen frame compositor (used by both main producer and multi-process WebView workers)
  function createFrameCompositor({ W, H, alpha, fps, fontMap, useVid, vidEl, staticBgCv, cam3dProject }) {
    const cv = document.createElement('canvas');
    cv.width = W; cv.height = H;
    const c2 = cv.getContext('2d', { alpha: true, willReadFrequently: true });
    const glassScratch = document.createElement('canvas');
    const svgCache = new Map();
    const dt = 1 / fps;
    let lastZoomStep = -1;

    return async function renderFrameBytes(frameIdx, t, dur, rate) {
      const hasZoomies = !!window.ZoomChar && S.widgets.some((w) => {
        const el = els.get(w.id);
        return el && el.querySelector('canvas.zc');
      });

      if (hasZoomies) {
        if (lastZoomStep < 0 || frameIdx <= lastZoomStep) {
          window.ZoomChar.begin(fps);
          lastZoomStep = -1;
        }
        for (let zi = lastZoomStep + 1; zi < frameIdx; zi++) {
          S.t = Math.min(dur, (zi * rate) / fps);
          paint();
          window.ZoomChar.step(dt);
        }
      }

      S.t = t;
      if (useVid && vidEl) await seekVideo(vidEl, t);
      paint();
      for (let g = 0; g < 3 && geo.pending; g++) { if (await geoResolve()) paint(); }
      if (hasZoomies) {
        window.ZoomChar.step(dt);
        lastZoomStep = frameIdx;
      }

      const maps = liveMaps();
      if (maps.length) {
        await Promise.all(maps.map((m) => waitMap(m)));
        await Promise.all(maps.map((m) => syncMapRender(m)));
      }

      // 1. Draw Backdrop (Alpha stays truly transparent!)
      c2.globalAlpha = 1;
      c2.filter = 'none';
      c2.shadowColor = 'transparent';
      c2.shadowBlur = 0;
      c2.shadowOffsetY = 0;

      if (alpha) {
        c2.clearRect(0, 0, W, H);
      } else if (S.settings.bg === 'green') {
        c2.fillStyle = '#00b140';
        c2.fillRect(0, 0, W, H);
      } else if (useVid && vidEl && vidEl.videoWidth) {
        const k = Math.max(W / vidEl.videoWidth, H / vidEl.videoHeight);
        const dw = vidEl.videoWidth * k, dh = vidEl.videoHeight * k;
        c2.fillStyle = '#000'; c2.fillRect(0, 0, W, H);
        c2.drawImage(vidEl, (W - dw) / 2, (H - dh) / 2, dw, dh);
      } else if (staticBgCv) {
        c2.drawImage(staticBgCv, 0, 0);
      } else {
        c2.fillStyle = '#000';
        c2.fillRect(0, 0, W, H);
      }

      // 2. Decode all changed widget SVGs in parallel on Chromium's image decoder threads
      const xmlSer = new XMLSerializer();
      const svgImgs = await Promise.all(S.widgets.map(async (w) => {
        const el = els.get(w.id);
        if (!el || !el.sv || !el.sv.innerHTML) return null;
        const svgEl = el.sv.firstElementChild;
        const rawSvg = svgEl ? xmlSer.serializeToString(svgEl) : el.sv.innerHTML;
        const fontName = FONTS[w.p.font] ? w.p.font : 'Inter';
        const cacheKey = fontName + '|' + rawSvg;
        const cached = svgCache.get(w.id);
        if (cached && cached.key === cacheKey) return cached.img;

        const fCss = fontMap.get(fontName) || '';
        const fam = FONTS[fontName] || FONTS.Inter;
        const styleBlock = `<style><![CDATA[${fCss}.t{font-family:${fam};font-variant-numeric:tabular-nums;}]]></style>`;
        const idx = rawSvg.indexOf('>');
        const fullSvg = idx >= 0 ? rawSvg.slice(0, idx + 1) + styleBlock + rawSvg.slice(idx + 1) : rawSvg;
        const img = await loadSvgImage(fullSvg, rawSvg);
        svgCache.set(w.id, { key: cacheKey, img });
        return img;
      }));

      // 3. Composite every widget in exact z-order onto W x H canvas
      for (let wi = 0; wi < S.widgets.length; wi++) {
        const w = S.widgets[wi];
        const el = els.get(w.id);
        if (!el) continue;

        c2.save();
        c2.globalAlpha = w.p.op != null ? w.p.op : 1;

        if (w.p.bg && w.p.bg !== 'none') {
          const rad = Math.min(w.p.rad || 0, w.w / 2, w.h / 2);
          c2.save();
          roundRectPath(c2, w.x, w.y, w.w, w.h, rad);
          c2.clip();

          if (w.p.bg === 'glass' && w.p.blur > 0 && !alpha) {
            const pad = Math.min(48, Math.ceil(w.p.blur * 2));
            const sx = Math.max(0, Math.floor(w.x - pad));
            const sy = Math.max(0, Math.floor(w.y - pad));
            const sw = Math.min(W - sx, Math.ceil(w.w + pad * 2));
            const sh = Math.min(H - sy, Math.ceil(w.h + pad * 2));
            if (sw > 0 && sh > 0) {
              if (glassScratch.width !== sw || glassScratch.height !== sh) {
                glassScratch.width = sw; glassScratch.height = sh;
              }
              const gctx = glassScratch.getContext('2d');
              gctx.clearRect(0, 0, sw, sh);
              gctx.drawImage(cv, sx, sy, sw, sh, 0, 0, sw, sh);
              c2.filter = `blur(${w.p.blur}px) saturate(1.3)`;
              c2.drawImage(glassScratch, 0, 0, sw, sh, sx, sy, sw, sh);
              c2.filter = 'none';
            }
          }

          c2.fillStyle = hexToRgba(w.p.bgc, w.p.bga != null ? w.p.bga : 0.4);
          c2.fillRect(w.x, w.y, w.w, w.h);

          if (w.p.bg === 'glass') {
            roundRectPath(c2, w.x + 0.5, w.y + 0.5, w.w - 1, w.h - 1, Math.max(0, rad - 0.5));
            c2.strokeStyle = 'rgba(255,255,255,0.12)';
            c2.lineWidth = 1;
            c2.stroke();
          } else if (w.p.bg === 'outline') {
            roundRectPath(c2, w.x + 1, w.y + 1, w.w - 2, w.h - 2, Math.max(0, rad - 1));
            c2.strokeStyle = w.p.ac || '#fff';
            c2.lineWidth = 2;
            c2.stroke();
          }
          c2.restore();
        }

        if (w._cam && cam3dProject) {
          const C = w._cam;
          const m3dSnap = el.map3d ? (mapSnapCache.get(el.map3d) || el.map3d.getCanvas()) : null;
          const camCv = await cam3dProject(w, C, m3dSnap);
          c2.save();
          const rad = C.shape === 'circle' ? Math.min(w.w, w.h) / 2 : (C.rad || 0);
          roundRectPath(c2, w.x, w.y, w.w, w.h, rad);
          c2.clip();
          c2.drawImage(camCv, w.x, w.y, w.w, w.h);
          c2.restore();
        }

        if (w._tiles && el.map) {
          const T = w._tiles;
          const mSnap = mapSnapCache.get(el.map) || el.map.getCanvas();
          c2.save();
          const rad = T.shape === 'circle' ? Math.min(w.w, w.h) / 2 : (T.rad || 0);
          roundRectPath(c2, w.x, w.y, w.w, w.h, rad);
          c2.clip();
          if (mSnap && mSnap.width > 0 && mSnap.height > 0) {
            c2.filter = (T.fx && FX[T.fx]) || 'none';
            c2.drawImage(mSnap, w.x, w.y, w.w, w.h);
            c2.filter = 'none';
          } else {
            c2.fillStyle = '#11151c';
            c2.fillRect(w.x, w.y, w.w, w.h);
          }
          c2.restore();
        }

        const svImg = svgImgs[wi];
        if (svImg) {
          c2.save();
          if (w.p.shadow) {
            c2.shadowColor = 'rgba(0,0,0,0.6)';
            c2.shadowBlur = 6;
            c2.shadowOffsetX = 0;
            c2.shadowOffsetY = 2;
          }
          c2.drawImage(svImg, w.x, w.y, w.w, w.h);
          c2.restore();
        }

        const zc = el.querySelector('canvas.zc');
        if (zc && zc.width > 0 && zc.height > 0) {
          c2.drawImage(zc, w.x, w.y, w.w, w.h);
        }

        c2.restore();
      }

      return new Uint8Array(c2.getImageData(0, 0, W, H).data.buffer);
    };
  }

  // Hidden isolated WebView renderer worker entrypoint (spawned for multi-process rendering)
  async function runExportWorkerProcess(boot) {
    try {
      if (typeof setPlaying === 'function' && S.playing) setPlaying(false);
      const rawCfg = await invoke('get_worker_job_config', { jobId: boot.jobId });
      const cfg = JSON.parse(rawCfg);

      if (Array.isArray(cfg.geoEntries)) {
        for (const [k, v] of cfg.geoEntries) GEO.cache.set(k, v);
      }
      geo.dead = true; // Workers never hit external Nominatim network API
      geoHook();

      if (Array.isArray(cfg.trackPts) && cfg.trackPts.length >= 2) {
        S.settings.roadSmooth = false;
        track = buildTrack(cfg.trackPts, cfg.srcLabel || 'Track');
      }
      restore(cfg.snapshot);
      if (typeof syncDOM === 'function') syncDOM();
      if (typeof styleDirty !== 'undefined') styleDirty = false;
      if (typeof paint === 'function') paint();

      const fontMap = new Map(Object.entries(cfg.fontMapObj || {}));
      let staticBgCv = null;
      if (!cfg.alpha) {
        if (cfg.bgKind === 'scene') {
          staticBgCv = document.createElement('canvas');
          staticBgCv.width = cfg.W; staticBgCv.height = cfg.H;
          const sceneImg = await loadSvgImage(SCENE);
          staticBgCv.getContext('2d').drawImage(sceneImg, 0, 0, cfg.W, cfg.H);
        } else if (cfg.bgKind === 'image' && cfg.bgImageDataUrl) {
          const im = await new Promise((res, rej) => {
            const img = new Image();
            img.onload = () => res(img);
            img.onerror = rej;
            img.src = cfg.bgImageDataUrl;
          });
          staticBgCv = document.createElement('canvas');
          staticBgCv.width = cfg.W; staticBgCv.height = cfg.H;
          const bctx = staticBgCv.getContext('2d');
          const k = Math.max(cfg.W / im.width, cfg.H / im.height);
          const dw = im.width * k, dh = im.height * k;
          bctx.fillStyle = '#000'; bctx.fillRect(0, 0, cfg.W, cfg.H);
          bctx.drawImage(im, (cfg.W - dw) / 2, (cfg.H - dh) / 2, dw, dh);
        }
      }

      const renderFrameBytes = createFrameCompositor({
        W: cfg.W,
        H: cfg.H,
        alpha: cfg.alpha,
        fps: cfg.fps,
        fontMap,
        useVid: false,
        vidEl: null,
        staticBgCv,
        cam3dProject: createCam3dProjector(),
      });

      const inFlight = [];
      for (;;) {
        const range = await invoke('claim_frame_range', { jobId: boot.jobId });
        if (!range) break;
        for (let i = range.start; i < range.end; i++) {
          const t = Math.min(cfg.dur, (i * cfg.rate) / cfg.fps);
          const rawBytes = await renderFrameBytes(i, t, cfg.dur, cfg.rate);
          const p = invoke('push_raw_frame', rawBytes, {
            headers: {
              'x-session-id': cfg.sessionId,
              'x-frame-index': String(i),
            },
          });
          inFlight.push(p);
          if (inFlight.length >= 3) await inFlight.shift();
        }
      }
      await Promise.all(inFlight);
    } catch (e) {
      await invoke('report_worker_error', {
        jobId: boot.jobId,
        error: String((e && e.message) || e || 'Worker error'),
      }).catch(() => {});
    }
  }

  if (window.__EXPORT_WORKER_BOOT__) {
    runExportWorkerProcess(window.__EXPORT_WORKER_BOOT__);
    return;
  }

  async function runDesktopExport(fps, format) {
    desktopExp.running = true;
    desktopExp.cancel = false;
    desktopExp.sessionId = null;
    let activeJobId = null;

    const W = (S.settings.W & ~1) || 1920;
    const H = (S.settings.H & ~1) || 1080;
    const P = planExport(fps);
    const saveT = S.t, wasPlaying = S.playing, saveGeoAt = GEO.qAt;

    const alpha = S.settings.bg === 'checker' || format === 'alpha_png_zip';
    const effFormat = S.settings.bg === 'checker' && format !== 'webm_vp9' ? 'alpha_png_zip' : format;
    const ext = effFormat === 'alpha_png_zip' ? 'zip' : effFormat === 'webm_vp9' ? 'webm' : 'mp4';
    const defName = `telemetry-${String(+P.rate)}x-${fps}fps${effFormat === 'alpha_png_zip' ? '-alpha-png' : ''}.${ext}`;

    let outPath = null;
    try {
      const defDir = await invoke('default_export_dir');
      if (dialog && typeof dialog.save === 'function') {
        outPath = await dialog.save({
          title: 'Save Telemetry Export',
          defaultPath: defDir ? `${defDir}/${defName}` : defName,
          filters: [{ name: ext.toUpperCase(), extensions: [ext] }]
        });
        if (!outPath) { desktopExp.running = false; return; }
      } else {
        outPath = `${defDir}/${defName}`;
      }
    } catch (e) {
      const defDir = await invoke('default_export_dir').catch(() => '');
      outPath = defDir ? `${defDir}/${defName}` : defName;
    }

    try {
      if (S.playing) setPlaying(false);
      progressUI('Starting Multi-Stage GPU + Encoder Pipeline…', 0, computeBadgeText());

      const session = await invoke('begin_export_session', {
        req: {
          outPath,
          width: W,
          height: H,
          fps,
          format: effFormat,
          backdropKind: 'raw_stream',
          sceneSvg: null,
          bgImagePngB64: null,
          fontBuffersB64: [],
          compute: {
            profile: compPref.profile || 'auto',
            customThreads: compPref.customThreads,
            forceGpu: compPref.forceGpu
          }
        }
      });
      desktopExp.sessionId = session.sessionId;

      const fontMap = await loadFontMap();

      // Pre-cache static backdrop (scene SVG or background photo) once!
      let staticBgCv = null;
      let bgImageDataUrl = null;
      const useVid = !!usingVideo();
      const vidEl = document.getElementById('vid');
      if (!alpha) {
        if (S.settings.bg === 'scene' || (S.settings.bg === 'media' && !media)) {
          staticBgCv = document.createElement('canvas');
          staticBgCv.width = W; staticBgCv.height = H;
          const sceneImg = await loadSvgImage(SCENE);
          staticBgCv.getContext('2d').drawImage(sceneImg, 0, 0, W, H);
        } else if (S.settings.bg === 'media' && media && media.kind === 'image') {
          const im = document.getElementById('bgimg');
          if (im && im.naturalWidth) {
            staticBgCv = document.createElement('canvas');
            staticBgCv.width = W; staticBgCv.height = H;
            const bctx = staticBgCv.getContext('2d');
            const k = Math.max(W / im.naturalWidth, H / im.naturalHeight);
            const dw = im.naturalWidth * k, dh = im.naturalHeight * k;
            bctx.fillStyle = '#000'; bctx.fillRect(0, 0, W, H);
            bctx.drawImage(im, (W - dw) / 2, (H - dh) / 2, dw, dh);
            try { bgImageDataUrl = staticBgCv.toDataURL('image/png'); } catch (e) {}
          }
        }
      }

      const engineDesc = `${session.encoderLabel}${session.gpuActive && session.gpuName ? ' · GPU: ' + session.gpuName : ''}`;
      resetMapsWithoutPreserveBuffer();
      if (typeof syncDOM === 'function' && typeof styleDirty !== 'undefined' && styleDirty) {
        syncDOM();
        styleDirty = false;
      }
      if (typeof paint === 'function') paint();
      const hasOsmTileWidget = S.widgets.some((w) => w.type.startsWith('map_') && w.p && w.p.style === 'osm' && (typeof TILES === 'undefined' || TILES.ok !== false));
      const hasMaps = liveMaps().length > 0 || hasOsmTileWidget;
      const canMultiProc = !useVid && !hasMaps && P.N >= 40 && session.threads >= 3;
      const desiredWorkers = canMultiProc ? Math.min(4, Math.max(2, Math.floor(session.threads / 2))) : 1;

      const t0 = performance.now();
      let usedMultiProc = false;

      if (desiredWorkers >= 2) {
        try {
          const trackPts = [];
          for (let ti = 0; ti < track.n; ti++) {
            trackPts.push({
              lat: track.lat[ti],
              lon: track.lon[ti],
              time: track.start + track.T[ti] * 1000,
              alt: track.altSyn ? null : track.alt[ti],
            });
          }
          const bgKind = S.settings.bg === 'green' ? 'green'
            : (S.settings.bg === 'media' && media && media.kind === 'image' && bgImageDataUrl) ? 'image'
            : 'scene';

          progressUI(`Launching ${desiredWorkers} parallel WebView processes…`, 0, engineDesc);
          const poolRes = await invoke('start_worker_pool', {
            req: {
              sessionId: session.sessionId,
              workerCount: desiredWorkers,
              totalFrames: P.N,
              chunkSize: 8,
              configJson: JSON.stringify({
                sessionId: session.sessionId,
                snapshot: snapshot(),
                trackPts,
                srcLabel,
                fps,
                W,
                H,
                alpha,
                bgKind,
                bgImageDataUrl,
                rate: P.rate,
                dur: P.dur,
                fontMapObj: Object.fromEntries(fontMap),
                geoEntries: Array.from(GEO.cache.entries()),
              }),
            },
          });
          activeJobId = poolRes.jobId;
          usedMultiProc = true;

          // Monitor real-time progress across multi-process WebViews + GPU + Encoder + SSD!
          const bootDeadline = performance.now() + 20000;
          for (;;) {
            if (desktopExp.cancel) throw new Error('cancelled');
            const wErr = await invoke('check_worker_error', { jobId: activeJobId });
            if (wErr) throw new Error(wErr);

            const prog = await invoke('get_export_progress', { sessionId: session.sessionId });
            const done = prog.framesQueued || 0;
            const enc = prog.framesEncoded || 0;
            const elSec = (performance.now() - t0) / 1000;
            const fpsActual = elSec > 0.25 && done > 0 ? (done / elSec).toFixed(1) : '--';
            const eta = done > 4 ? (elSec / done) * (P.N - done) : 0;

            progressUI(
              `Parallel Render (${desiredWorkers} processes): ${done} / ${P.N}`,
              done / P.N,
              `${engineDesc} · Encoded ${enc}/${P.N} · ${fpsActual} fps · ~${clockFmt(eta)} left`
            );

            if (done >= P.N) break;
            if (done === 0 && performance.now() > bootDeadline) {
              // Graceful fallback if hidden worker startup is blocked on this host
              await invoke('stop_worker_pool', { jobId: activeJobId }).catch(() => {});
              activeJobId = null;
              usedMultiProc = false;
              break;
            }
            await sleep(90);
          }

          if (usedMultiProc && activeJobId) {
            await invoke('stop_worker_pool', { jobId: activeJobId }).catch(() => {});
            activeJobId = null;
          }
        } catch (poolErr) {
          if (String(poolErr && poolErr.message || poolErr).includes('cancelled')) throw poolErr;
          if (activeJobId) {
            await invoke('stop_worker_pool', { jobId: activeJobId }).catch(() => {});
            activeJobId = null;
          }
          // Only fall back cleanly if 0 frames were pushed so far; otherwise surface error
          const prog = await invoke('get_export_progress', { sessionId: session.sessionId }).catch(() => ({ framesQueued: 0 }));
          if (prog.framesQueued > 0) throw poolErr;
          usedMultiProc = false;
        }
      }

      if (!usedMultiProc) {
        const renderFrameBytes = createFrameCompositor({
          W,
          H,
          alpha,
          fps,
          fontMap,
          useVid,
          vidEl,
          staticBgCv,
          cam3dProject: createCam3dProjector(),
        });

        geoHook();
        const inFlight = [];
        const maxInFlight = Math.max(4, Math.min(10, session.threads));

        for (let i = 0; i < P.N; i++) {
          if (desktopExp.cancel) throw new Error('cancelled');
          const t = Math.min(P.dur, (i * P.rate) / fps);
          const rawBytes = await renderFrameBytes(i, t, P.dur, P.rate);

          const sendPromise = invoke('push_raw_frame', rawBytes, {
            headers: {
              'x-session-id': session.sessionId,
              'x-frame-index': String(i),
            },
          });
          inFlight.push(sendPromise);
          if (inFlight.length >= maxInFlight) {
            await inFlight.shift();
          }

          if (i % 3 === 0 || i === P.N - 1) {
            const elSec = (performance.now() - t0) / 1000;
            const eta = i > 0 ? (elSec / (i + 1)) * (P.N - (i + 1)) : 0;
            const fpsActual = elSec > 0.1 ? ((i + 1) / elSec).toFixed(1) : '--';
            progressUI(
              `Rendering frame ${i + 1} of ${P.N}`,
              (i + 1) / P.N,
              `${engineDesc} · ${fpsActual} fps · ~${clockFmt(eta)} left`
            );
            await sleep(0);
          }
        }

        await Promise.all(inFlight);
      }

      progressUI('Finalizing export…', 1, 'Flushing GPU / Encoder & SSD Disk Writer threads');
      const res = await invoke('finish_export_session', { sessionId: session.sessionId });
      desktopExp.sessionId = null;

      XT.textContent = 'Export finished';
      const mb = (res.sizeBytes / 1048576).toFixed(1);
      const sec = (res.elapsedMs / 1000).toFixed(1);
      XB.innerHTML = `
        <div class="xmsg">Saved with ${esc(res.encoderLabel)}</div>
        <div class="xsub">${res.framesWritten} frames · ${rateLabel(P.rate)} speed · ${clockFmt(P.outDur)} · ${mb} MB · ${sec}s</div>
        <div class="info" style="margin-top:8px;word-break:break-all">${esc(res.outPath)}</div>
        <div class="btns" style="margin-top:14px">
          ${opener && typeof opener.revealItemInDir === 'function' ? '<button class="ib line" id="xreveal">Show in folder</button>' : ''}
          <button class="ib fill" id="xdone">Done</button>
        </div>`;
      const revBtn = document.getElementById('xreveal');
      if (revBtn) revBtn.onclick = () => opener.revealItemInDir(res.outPath).catch(() => {});
      document.getElementById('xdone').onclick = closeX;
    } catch (e) {
      if (activeJobId) {
        invoke('stop_worker_pool', { jobId: activeJobId }).catch(() => {});
        activeJobId = null;
      }
      if (desktopExp.sessionId) {
        invoke('cancel_export_session', { sessionId: desktopExp.sessionId }).catch(() => {});
        desktopExp.sessionId = null;
      }
      if (e && String(e.message || e).includes('cancelled')) {
        closeX();
        toast('Export cancelled.');
      } else {
        console.error(e);
        XT.textContent = 'Export failed';
        XB.innerHTML = `<div class="xmsg">Something went wrong.</div><div class="xsub">${esc((e && e.message) || e)}</div><div class="btns" style="margin-top:14px"><button class="ib line" id="xdone">Close</button></div>`;
        document.getElementById('xdone').onclick = closeX;
      }
    } finally {
      geoUnhook(); GEO.qAt = saveGeoAt;
      if (window.ZoomChar) window.ZoomChar.end();
      desktopExp.running = false;
      S.t = saveT;
      if (usingVideo()) {
        try { document.getElementById('vid').currentTime = Math.max(0, S.t - S.settings.offset); } catch (e) {}
      }
      touch(); renderInspector();
      if (wasPlaying) setPlaying(true);
    }
  }

  async function openDesktopExport() {
    if (desktopExp.running) { XM.hidden = false; return; }
    if (S.playing) setPlaying(false);
    if (!sysInfo) sysInfo = await invoke('get_system_compute_info').catch(() => null);

    const W = S.settings.W, H = S.settings.H, al = S.settings.bg === 'checker';
    const hasVp9 = !!(sysInfo && sysInfo.ffmpegAvailable && sysInfo.hwEncoders.includes('libvpx-vp9'));

    XT.textContent = 'Export video';
    XB.innerHTML = `
      <div class="info">Exact screen render + Rust GPU &amp; multi-core acceleration (${esc(computeBadgeText())}).</div>
      <dl class="stat">
        <dt>Speed</dt><dd>${rateLabel(S.rate)}</dd>
        <dt>Timeline</dt><dd>${clockFmt(track.dur)}</dd>
        <dt>Video length</dt><dd id="xLen"></dd>
        <dt>Frames</dt><dd id="xFr"></dd>
        <dt>Size</dt><dd>${W} × ${H}</dd>
      </dl>
      <label class="row"><span>Frame rate</span><select id="xfps"><option value="24">24 fps</option><option value="30" selected>30 fps</option><option value="60">60 fps</option></select></label>
      ${al ? `<div class="info">Backdrop is set to Alpha, so export preserves a true transparent background as a parallel-compressed PNG sequence (.zip).</div>` : `
      <label class="row"><span>Format</span><select id="xfmt">
        <option value="mp4_h264" selected>MP4 (H.264 · Parallel / Hardware)</option>
        ${hasVp9 ? '<option value="webm_vp9">WebM (VP9)</option>' : ''}
        <option value="alpha_png_zip">PNG Sequence (.zip)</option>
      </select></label>`}
      ${renderComputeControlsHTML('x')}
      <div class="btns" style="margin-top:14px"><button class="ib fill" id="xgo">Start export</button><button class="ib line" id="xno">Cancel</button></div>`;

    bindComputeControls(XB, 'x');
    const upd = () => {
      const fps = +document.getElementById('xfps').value, P = planExport(fps);
      document.getElementById('xLen').textContent = clockFmt(P.outDur);
      document.getElementById('xFr').textContent = P.N.toLocaleString();
    };
    document.getElementById('xfps').onchange = upd; upd();

    document.getElementById('xgo').onclick = () => {
      const fps = +document.getElementById('xfps').value;
      const fmt = al ? 'alpha_png_zip' : document.getElementById('xfmt').value;
      runDesktopExport(fps, fmt);
    };
    document.getElementById('xno').onclick = closeX;
    XM.hidden = false;
  }

  const topHeader = document.querySelector('header.top');
  if (topHeader) {
    topHeader.addEventListener('click', (e) => {
      if (e.target.closest('#bExp')) {
        e.stopImmediatePropagation(); e.preventDefault();
        openDesktopExport();
      }
    }, true);
  }
  XM.addEventListener('click', (e) => { if (e.target === XM && desktopExp.running) e.stopImmediatePropagation(); }, true);
  const xClose = document.getElementById('xclose');
  if (xClose) {
    xClose.addEventListener('click', (e) => {
      if (desktopExp.running) {
        e.stopImmediatePropagation();
        desktopExp.cancel = true;
        if (desktopExp.sessionId) invoke('cancel_export_session', { sessionId: desktopExp.sessionId }).catch(() => {});
      }
    }, true);
  }
})();
