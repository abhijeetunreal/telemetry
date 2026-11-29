(function () {
  'use strict';

  const TAURI = window.__TAURI__;
  if (!TAURI || !TAURI.core || typeof TAURI.core.invoke !== 'function') {
    return; // Running in plain web browser; keep pure web app behavior untouched.
  }

  const invoke = TAURI.core.invoke;
  const dialog = TAURI.dialog;
  const opener = TAURI.opener;

  const COMP_LS = 'telemetry-compute-v1';
  let sysInfo = null;
  let compPref = { profile: 'auto', customThreads: null, forceGpu: null };
  try {
    const saved = JSON.parse(localStorage.getItem(COMP_LS) || 'null');
    if (saved && typeof saved === 'object') {
      compPref = { ...compPref, ...saved };
    }
  } catch (e) {}

  function saveCompPref() {
    try {
      localStorage.setItem(COMP_LS, JSON.stringify(compPref));
    } catch (e) {}
  }

  // Load hardware detection from Rust backend immediately
  invoke('get_system_compute_info')
    .then((info) => {
      sysInfo = info;
      if (!compPref.profile) compPref.profile = info.bestProfileId || 'auto';
      if (typeof renderInspector === 'function' && !selW()) {
        renderInspector();
      }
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
    if (!sysInfo) {
      return '<div class="info">Detecting system CPU, GPU, and hardware video encoders…</div>';
    }
    const opts = sysInfo.presets
      .map(
        (p) =>
          `<option value="${esc(p.id)}"${compPref.profile === p.id ? ' selected' : ''}>${esc(p.label)}</option>`
      )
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
      <label class="row">
        <span>Compute power</span>
        <select id="${prefix}CompProf">${opts}</select>
      </label>
      <label class="row">
        <span>CPU threads</span>
        <input type="range" id="${prefix}CompThr" min="1" max="${sysInfo.logicalThreads}" step="1" value="${effThreads}">
        <output id="${prefix}CompThrOut">${effThreads}</output>
      </label>
      ${hasHwGpu ? `
      <label class="row tg">
        <span>GPU acceleration</span>
        <span class="sw"><input type="checkbox" id="${prefix}CompGpu"${effGpu ? ' checked' : ''}><i></i></span>
      </label>` : ''}
      <div class="info" style="margin-top:6px">Auto selects the best GPU + multi-core CPU configuration for this PC. Lower threads if you want quieter fans while exporting.</div>
    `;
  }

  function bindComputeControls(root, prefix, onChange) {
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
      if (pr && thrEl && thrOut) {
        thrEl.value = pr.threads;
        thrOut.textContent = pr.threads;
      }
      if (pr && gpuEl) {
        gpuEl.checked = !!pr.useGpu;
      }
      saveCompPref();
      if (onChange) onChange();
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
        if (onChange) onChange();
      });
    }
  }

  // Append collapsed "Compute & Hardware" section to Canvas inspector (only when no widget selected)
  const prevInspector = window.inspectorHTML;
  window.inspectorHTML = function () {
    const h = prevInspector();
    if (typeof selW === 'function' && selW()) return h;
    const secHtml = `<details class="sec" id="compSec"><summary>Compute &amp; Hardware</summary><div class="sb" id="compBody">${renderComputeControlsHTML('insp')}</div></details>`;
    return h + secHtml;
  };

  // Re-bind controls whenever inspector re-renders
  const inspEl = document.getElementById('insp');
  if (inspEl) {
    new MutationObserver(() => {
      const body = document.getElementById('compBody');
      if (body) bindComputeControls(body, 'insp');
    }).observe(inspEl, { childList: true });
  }

  // Helpers for export
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const rateLabel = (r) => (Number.isInteger(r) ? r : +r.toFixed(2)) + '×';
  const clockFmt = (s) => {
    s = Math.max(0, Math.round(s));
    const h = Math.floor(s / 3600);
    const m = Math.floor((s % 3600) / 60);
    return (h ? h + ':' + String(m).padStart(2, '0') : m) + ':' + String(s % 60).padStart(2, '0');
  };

  function bytesToBase64(u8) {
    let bin = '';
    const chunk = 0x8000;
    for (let i = 0; i < u8.length; i += chunk) {
      bin += String.fromCharCode.apply(null, u8.subarray(i, i + chunk));
    }
    return btoa(bin);
  }

  function dataUrlToBase64(url) {
    const idx = url.indexOf(',');
    return idx >= 0 ? url.slice(idx + 1) : '';
  }

  async function fetchFontsForResvg() {
    // resvg/usvg fontdb loads TTF/OTF buffers; request with an older UA or skip gracefully if offline
    try {
      const link = document.querySelector('link[href*="fonts.googleapis.com/css2"]');
      if (!link) return [];
      // System fonts are already loaded into fontdb; try fetching CSS in case TTF urls are present
      const css = await (await fetch(link.href)).text();
      const urls = [...css.matchAll(/url\(([^)]+\.(?:ttf|otf)[^)]*)\)/gi)].map((m) =>
        m[1].replace(/['"]/g, '')
      );
      const unique = [...new Set(urls)].slice(0, 8);
      const out = [];
      for (const u of unique) {
        try {
          const buf = await (await fetch(u)).arrayBuffer();
          out.push(bytesToBase64(new Uint8Array(buf)));
        } catch (e) {}
      }
      return out;
    } catch (e) {
      return [];
    }
  }

  function injectSvgFont(svgStr, fontName) {
    const fam = (typeof FONTS !== 'undefined' && FONTS[fontName]) ? FONTS[fontName] : "'Inter', sans-serif";
    const styleTag = `<style>.t{font-family:${fam};}</style>`;
    const idx = svgStr.indexOf('>');
    if (idx < 0) return svgStr;
    return svgStr.slice(0, idx + 1) + styleTag + svgStr.slice(idx + 1);
  }

  function stageCSSOnly() {
    const keep = /(^|[^\w-])(\.stage|#bgl|#scene|\.checker|#wl|\.w|\.plane|\.psv|\.pcv|\.sv|\.cam|\.cv)(?![\w-])/;
    const skip = /:root|\.app|\.preview|:hover|\.sel|\.showgrid|\.showsafe/;
    let out = '';
    for (const sh of document.styleSheets) {
      let rules;
      try {
        if (!sh.ownerNode || sh.ownerNode.tagName !== 'STYLE') continue;
        rules = sh.cssRules;
      } catch (e) {
        continue;
      }
      for (const r of rules) {
        if (r.type === 1 && keep.test(r.selectorText) && !skip.test(r.selectorText)) {
          out += r.cssText + '\n';
        }
      }
    }
    return out;
  }

  async function fontCSSForWebview() {
    try {
      const used = new Set(S.widgets.map((w) => (FONTS[w.p.font] ? w.p.font : 'Inter')));
      const link = document.querySelector('link[href*="fonts.googleapis.com/css2"]');
      if (!link) return '';
      const css = await (await fetch(link.href)).text();
      const re = /\/\*\s*([\w-]+)\s*\*\/\s*@font-face\s*\{([^}]*)\}/g;
      const groups = new Map();
      let m;
      while ((m = re.exec(css))) {
        if (m[1] !== 'latin') continue;
        const b = m[2];
        const fam = (/font-family:\s*'?([^';]+)'?/.exec(b) || [])[1];
        if (!fam || !used.has(fam.trim())) continue;
        const wt = (/font-weight:\s*([^;]+)/.exec(b) || [, '400'])[1]
          .trim()
          .split(/\s+/)
          .map(Number);
        const url = (/url\(([^)]+)\)/.exec(b) || [])[1];
        if (!url) continue;
        const key = fam + '|' + url;
        const g = groups.get(key) || { fam: fam.trim(), url: url.replace(/['"]/g, ''), min: 1e4, max: 0 };
        g.min = Math.min(g.min, ...wt);
        g.max = Math.max(g.max, ...wt);
        groups.set(key, g);
      }
      let out = '';
      for (const g of groups.values()) {
        const buf = await (await fetch(g.url)).arrayBuffer();
        out += `@font-face{font-family:'${g.fam}';font-style:normal;font-weight:${g.min} ${g.max};src:url(data:font/woff2;base64,${bytesToBase64(new Uint8Array(buf))}) format('woff2')}\n`;
      }
      return out;
    } catch (e) {
      return '';
    }
  }

  function liveMaps() {
    const a = [];
    for (const e of els.values()) {
      if (e.map) a.push(e.map);
      if (e.map3d) a.push(e.map3d);
    }
    return a;
  }

  async function waitMap(m, limit = 12000) {
    const t0 = performance.now();
    for (;;) {
      let ok = true;
      try {
        ok = m.loaded() && m.areTilesLoaded();
      } catch (e) {}
      if (ok || performance.now() - t0 > limit || desktopExp.cancel) return;
      await sleep(30);
    }
  }

  function grabMap(m) {
    return new Promise((res) => {
      let done = false;
      const fin = (v) => {
        if (!done) {
          done = true;
          res(v);
        }
      };
      m.once('render', () => {
        try {
          const c = m.getCanvas();
          const k = document.createElement('canvas');
          k.width = c.width;
          k.height = c.height;
          k.getContext('2d').drawImage(c, 0, 0);
          fin(k.toDataURL('image/png'));
        } catch (e) {
          fin(null);
        }
      });
      try {
        m.triggerRepaint();
      } catch (e) {
        fin(null);
      }
      setTimeout(() => fin(null), 4000);
    });
  }

  function seekVideo(v, t) {
    return new Promise((res) => {
      const target = Math.max(0, t - S.settings.offset);
      let done = false;
      const fin = () => {
        if (!done) {
          done = true;
          v.removeEventListener('seeked', fin);
          res();
        }
      };
      v.addEventListener('seeked', fin);
      v.currentTime = Math.min(target, v.duration || target);
      setTimeout(fin, 3000);
    });
  }

  function snapCoverPng(src, sw, sh, cv, W, H) {
    const ctx = cv.getContext('2d');
    const k = Math.max(W / sw, H / sh);
    const dw = sw * k;
    const dh = sh * k;
    ctx.fillStyle = '#000';
    ctx.fillRect(0, 0, W, H);
    ctx.drawImage(src, (W - dw) / 2, (H - dh) / 2, dw, dh);
    return cv.toDataURL('image/png');
  }

  const XM = document.getElementById('xmodal');
  const XT = document.getElementById('xtitle');
  const XB = document.getElementById('xbody');
  const desktopExp = { running: false, cancel: false, sessionId: null };

  function closeX() {
    XM.hidden = true;
  }

  function progressUI(msg, frac, sub) {
    XB.innerHTML = `<div class="xmsg">${esc(msg)}</div><div class="xbar"><i style="width:${Math.round(frac * 100)}%"></i></div><div class="xsub">${esc(sub || '')}</div><div class="btns" style="margin-top:14px"><button class="ib line" id="xcancel">Cancel</button></div>`;
    document.getElementById('xcancel').onclick = async () => {
      desktopExp.cancel = true;
      const btn = document.getElementById('xcancel');
      if (btn) {
        btn.disabled = true;
        btn.textContent = 'Cancelling…';
      }
      if (desktopExp.sessionId) {
        invoke('cancel_export_session', { sessionId: desktopExp.sessionId }).catch(() => {});
      }
    };
  }

  function planExport(fps) {
    const rate = S.rate;
    const dur = track.dur;
    const N = Math.ceil((dur * fps) / rate - 1e-9) + 1;
    return { rate, dur, N, outDur: N / fps };
  }

  function hasComplexWebViewWidgets() {
    // Emoji-heavy widgets, 3D perspective CSS maps, or live OSM MapLibre tiles render most faithfully via stage capture + Rust GPU encode
    const emojiTypes = new Set([
      'fun_animal',
      'fun_wthere',
      'fun_snack',
      'fun_joke',
      'fun_badge',
      'fun_units',
      'fun_treat',
      'fun_hill',
      'fun_ekg',
      'fun_rocket'
    ]);
    return S.widgets.some(
      (w) =>
        emojiTypes.has(w.type) ||
        w.type === 'zoom_char' ||
        w.type === 'map_3d' ||
        (w.type.startsWith('map_') && w.p.style === 'osm')
    );
  }

  async function runDesktopExport(fps, format, renderMode) {
    desktopExp.running = true;
    desktopExp.cancel = false;
    desktopExp.sessionId = null;

    const W = (S.settings.W & ~1) || 1920;
    const H = (S.settings.H & ~1) || 1080;
    const P = planExport(fps);
    const saveT = S.t;
    const wasPlaying = S.playing;

    const ext = format === 'alpha_png_zip' ? 'zip' : format === 'webm_vp9' ? 'webm' : 'mp4';
    const defName = `telemetry-${String(+P.rate)}x-${fps}fps${format === 'alpha_png_zip' ? '-alpha-png' : ''}.${ext}`;

    let outPath = null;
    try {
      const defDir = await invoke('default_export_dir');
      if (dialog && typeof dialog.save === 'function') {
        outPath = await dialog.save({
          title: 'Save Telemetry Export',
          defaultPath: defDir ? `${defDir}/${defName}` : defName,
          filters: [{ name: ext.toUpperCase(), extensions: [ext] }]
        });
        if (!outPath) {
          desktopExp.running = false;
          return; // User cancelled save dialog
        }
      } else {
        outPath = `${defDir}/${defName}`;
      }
    } catch (e) {
      const defDir = await invoke('default_export_dir').catch(() => '');
      outPath = defDir ? `${defDir}/${defName}` : defName;
    }

    try {
      if (S.playing) setPlaying(false);
      progressUI('Initializing Rust GPU & CPU engine…', 0, computeBadgeText());

      const alpha = format === 'alpha_png_zip' || S.settings.bg === 'checker';
      const useVid = !!usingVideo();
      let backdropKind = 'scene';
      if (alpha) backdropKind = 'alpha';
      else if (S.settings.bg === 'green') backdropKind = 'green';
      else if (useVid) backdropKind = 'video';
      else if (S.settings.bg === 'media' && media && media.kind === 'image') backdropKind = 'image';

      let bgImagePngB64 = null;
      if (backdropKind === 'image') {
        const im = document.getElementById('bgimg');
        if (im && im.naturalWidth) {
          const snap = document.createElement('canvas');
          snap.width = W;
          snap.height = H;
          bgImagePngB64 = dataUrlToBase64(snapCoverPng(im, im.naturalWidth, im.naturalHeight, snap, W, H));
        }
      }

      const fontBuffers = renderMode === 'native' ? await fetchFontsForResvg() : [];

      const session = await invoke('begin_export_session', {
        req: {
          outPath,
          width: W,
          height: H,
          fps,
          format,
          backdropKind,
          sceneSvg: backdropKind === 'scene' ? SCENE : null,
          bgImagePngB64,
          fontBuffersB64: fontBuffers,
          compute: {
            profile: compPref.profile || 'auto',
            customThreads: compPref.customThreads,
            forceGpu: compPref.forceGpu
          }
        }
      });
      desktopExp.sessionId = session.sessionId;

      const t0 = performance.now();
      const engineDesc = `${session.encoderLabel}${session.gpuActive && session.gpuName ? ' · GPU: ' + session.gpuName : ''}`;

      if (renderMode === 'native' && !useVid) {
        // Ultra-fast Native Rust Parallel SVG + wgpu GPU Composite Path
        const batchSize = Math.max(4, Math.min(16, session.threads));
        let batch = [];

        for (let i = 0; i < P.N; i++) {
          if (desktopExp.cancel) throw new Error('cancelled');
          const t = Math.min(P.dur, (i * P.rate) / fps);
          S.t = t;
          const cur = sampleAt(t);

          const layers = S.widgets.map((w) => {
            const rawSvg = svgFor(w, cur, false);
            return {
              x: Math.round(w.x),
              y: Math.round(w.y),
              w: Math.max(1, Math.round(w.w)),
              h: Math.max(1, Math.round(w.h)),
              op: w.p.op != null ? w.p.op : 1,
              bg: w.p.bg || 'none',
              bgc: w.p.bgc || '#0b0d12',
              bga: w.p.bga != null ? w.p.bga : 0.4,
              rad: w.p.rad != null ? w.p.rad : 0,
              blur: w.p.blur != null ? w.p.blur : 0,
              ac: w.p.ac || '#8ab4ff',
              shadow: !!w.p.shadow,
              svg: injectSvgFont(rawSvg, w.p.font),
              canvasPngB64: null
            };
          });

          batch.push({ index: i, layers, videoFrameRgbaB64: null, videoFrameW: null, videoFrameH: null });

          if (batch.length >= batchSize || i === P.N - 1) {
            await invoke('push_native_frames_batch', {
              sessionId: session.sessionId,
              frames: batch
            });
            batch = [];
            const el = (performance.now() - t0) / 1000;
            const eta = i > 0 ? (el / (i + 1)) * (P.N - (i + 1)) : 0;
            progressUI(
              `Rendering frame ${i + 1} of ${P.N}`,
              (i + 1) / P.N,
              `${engineDesc} · ~${clockFmt(eta)} left`
            );
            await sleep(0);
          }
        }
      } else {
        // Hybrid WebView Stage Render -> Rust GPU (YUV420p) + Multi-Core CPU Encoder Path
        const css = stageCSSOnly();
        const fonts = await fontCSSForWebview();
        const head = `<svg xmlns="http://www.w3.org/2000/svg" width="${W}" height="${H}" viewBox="0 0 ${W} ${H}"><style><![CDATA[${fonts}${css}]]></style><foreignObject x="0" y="0" width="${W}" height="${H}">`;
        const tail = '</foreignObject></svg>';

        const cv = document.createElement('canvas');
        cv.width = W;
        cv.height = H;
        const c2 = cv.getContext('2d', { willReadFrequently: true });
        const snapCv = document.createElement('canvas');
        snapCv.width = W;
        snapCv.height = H;
        const vidEl = document.getElementById('vid');
        let bgUrl = null;
        if (backdropKind === 'image' && bgImagePngB64) {
          bgUrl = 'data:image/png;base64,' + bgImagePngB64;
        }

        if (window.ZoomChar) window.ZoomChar.begin(fps);

        const batchSize = 4;
        let rgbaBatch = [];

        for (let i = 0; i < P.N; i++) {
          if (desktopExp.cancel) throw new Error('cancelled');
          const t = Math.min(P.dur, (i * P.rate) / fps);
          S.t = t;

          let vidSnap = null;
          if (useVid && vidEl) {
            await seekVideo(vidEl, t);
            try {
              const ctxS = snapCv.getContext('2d');
              const k = Math.max(W / vidEl.videoWidth, H / vidEl.videoHeight);
              const dw = vidEl.videoWidth * k;
              const dh = vidEl.videoHeight * k;
              ctxS.fillStyle = '#000';
              ctxS.fillRect(0, 0, W, H);
              ctxS.drawImage(vidEl, (W - dw) / 2, (H - dh) / 2, dw, dh);
              vidSnap = snapCv.toDataURL('image/jpeg', 0.92);
            } catch (e) {}
          }

          paint();
          if (window.ZoomChar) window.ZoomChar.step(1 / fps);

          const maps = liveMaps();
          const grabs = new Map();
          if (maps.length) {
            await Promise.all(maps.map((m) => waitMap(m)));
            for (const m of maps) grabs.set(m.getCanvas(), await grabMap(m));
          }

          const st = document.getElementById('stage');
          const cl = st.cloneNode(true);
          cl.removeAttribute('class');
          cl.className = 'stage';
          cl.style.cssText = `position:absolute;left:0;top:0;width:${W}px;height:${H}px;transform:none;border-radius:0;overflow:hidden${alpha ? ';background:transparent' : ''}`;
          if (alpha) {
            const bg = cl.querySelector('#bgl');
            if (bg) {
              bg.className = '';
              bg.style.background = 'none';
            }
            const sc = cl.querySelector('#scene');
            if (sc) sc.style.display = 'none';
          }
          for (const q of ['#grid', '#safe', '#guides']) {
            const e = cl.querySelector(q);
            if (e) e.remove();
          }
          cl.querySelectorAll('.ol,.h').forEach((e) => e.remove());
          cl.querySelectorAll('.w.sel').forEach((e) => e.classList.remove('sel'));

          const live = [...st.querySelectorAll('canvas')];
          const cc = [...cl.querySelectorAll('canvas')];
          cc.forEach((c, idx) => {
            let url = grabs.get(live[idx]);
            const im = document.createElement('img');
            if (!url && live[idx] && live[idx].classList.contains('zc')) {
              try {
                url = live[idx].toDataURL('image/png');
              } catch (e) {}
              im.className = 'zc';
            }
            im.setAttribute('style', (c.getAttribute('style') || '') + ';position:absolute;left:0;top:0');
            if (url) im.setAttribute('src', url);
            c.replaceWith(im);
          });

          cl.querySelectorAll('.maplibregl-map').forEach((e) => {
            e.style.overflow = 'hidden';
          });
          cl.querySelectorAll('.maplibregl-control-container').forEach((e) => e.remove());
          const vNode = cl.querySelector('#vid');
          if (vNode) {
            if (vidSnap) {
              const im = document.createElement('img');
              im.setAttribute('src', vidSnap);
              im.setAttribute('style', 'display:block');
              vNode.replaceWith(im);
            } else {
              vNode.remove();
            }
          }
          const biNode = cl.querySelector('#bgimg');
          if (biNode) {
            if (backdropKind === 'image' && bgUrl) biNode.setAttribute('src', bgUrl);
            else biNode.removeAttribute('src');
          }

          const svg = head + new XMLSerializer().serializeToString(cl) + tail;
          const img = new Image();
          await new Promise((res, rej) => {
            img.onload = res;
            img.onerror = () => rej(new Error('Frame render failed'));
            img.src = 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(svg);
          });
          c2.clearRect(0, 0, W, H);
          c2.drawImage(img, 0, 0, W, H);

          const imgData = c2.getImageData(0, 0, W, H);
          rgbaBatch.push({ rgbaB64: bytesToBase64(imgData.data) });

          if (rgbaBatch.length >= batchSize || i === P.N - 1) {
            await invoke('push_rgba_frames_batch', {
              sessionId: session.sessionId,
              frames: rgbaBatch
            });
            rgbaBatch = [];
            const el = (performance.now() - t0) / 1000;
            const eta = i > 0 ? (el / (i + 1)) * (P.N - (i + 1)) : 0;
            progressUI(
              `Rendering frame ${i + 1} of ${P.N}`,
              (i + 1) / P.N,
              `${engineDesc} · ~${clockFmt(eta)} left`
            );
            await sleep(0);
          }
        }
      }

      progressUI('Finalizing file…', 1, 'Muxing video stream in Rust');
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
      if (revBtn) {
        revBtn.onclick = () => opener.revealItemInDir(res.outPath).catch(() => {});
      }
      document.getElementById('xdone').onclick = closeX;
    } catch (e) {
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
      if (window.ZoomChar) window.ZoomChar.end();
      desktopExp.running = false;
      S.t = saveT;
      if (usingVideo()) {
        try {
          document.getElementById('vid').currentTime = Math.max(0, S.t - S.settings.offset);
        } catch (e) {}
      }
      touch();
      renderInspector();
      if (wasPlaying) setPlaying(true);
    }
  }

  async function openDesktopExport() {
    if (desktopExp.running) {
      XM.hidden = false;
      return;
    }
    if (S.playing) setPlaying(false);
    if (!sysInfo) {
      sysInfo = await invoke('get_system_compute_info').catch(() => null);
    }

    const W = S.settings.W;
    const H = S.settings.H;
    const al = S.settings.bg === 'checker';
    const hasVp9 = !!(sysInfo && sysInfo.ffmpegAvailable && sysInfo.hwEncoders.includes('libvpx-vp9'));
    const complex = hasComplexWebViewWidgets() || usingVideo();

    XT.textContent = 'Export video';
    XB.innerHTML = `
      <div class="info">Exporting natively with Rust GPU &amp; multi-core acceleration (${esc(computeBadgeText())}).</div>
      <dl class="stat">
        <dt>Speed</dt><dd>${rateLabel(S.rate)}</dd>
        <dt>Timeline</dt><dd>${clockFmt(track.dur)}</dd>
        <dt>Video length</dt><dd id="xLen"></dd>
        <dt>Frames</dt><dd id="xFr"></dd>
        <dt>Size</dt><dd>${W} × ${H}</dd>
      </dl>
      <label class="row"><span>Frame rate</span><select id="xfps"><option value="24">24 fps</option><option value="30" selected>30 fps</option><option value="60">60 fps</option></select></label>
      ${al ? '<div class="info">Backdrop is set to Alpha, so export saves a parallel-compressed transparent PNG sequence (.zip).</div>' : `
      <label class="row"><span>Format</span><select id="xfmt">
        <option value="mp4_h264" selected>MP4 (H.264 · Hardware/Native)</option>
        ${hasVp9 ? '<option value="webm_vp9">WebM (VP9)</option>' : ''}
        <option value="alpha_png_zip">PNG Sequence (.zip)</option>
      </select></label>`}
      ${renderComputeControlsHTML('x')}
      <label class="row"><span>Pipeline</span><select id="xmode">
        <option value="auto"${!complex ? ' selected' : ''}>${complex ? 'Hybrid (WebView + Rust GPU Encode)' : 'Turbo (Pure Rust GPU + Multi-Core)'}</option>
        <option value="native">Pure Rust SVG + GPU (Fastest)</option>
        <option value="hybrid"${complex ? ' selected' : ''}>Exact Stage + Rust GPU Encode</option>
      </select></label>
      <div class="btns" style="margin-top:14px"><button class="ib fill" id="xgo">Start export</button><button class="ib line" id="xno">Cancel</button></div>`;

    bindComputeControls(XB, 'x');

    const upd = () => {
      const fps = +document.getElementById('xfps').value;
      const P = planExport(fps);
      document.getElementById('xLen').textContent = clockFmt(P.outDur);
      document.getElementById('xFr').textContent = P.N.toLocaleString();
    };
    document.getElementById('xfps').onchange = upd;
    upd();

    document.getElementById('xgo').onclick = () => {
      const fps = +document.getElementById('xfps').value;
      const fmt = al ? 'alpha_png_zip' : document.getElementById('xfmt').value;
      let mode = document.getElementById('xmode').value;
      if (mode === 'auto') mode = complex ? 'hybrid' : 'native';
      runDesktopExport(fps, fmt, mode);
    };
    document.getElementById('xno').onclick = closeX;
    XM.hidden = false;
  }

  // Intercept Export button click in capture phase on header so native Rust export opens cleanly
  const topHeader = document.querySelector('header.top');
  if (topHeader) {
    topHeader.addEventListener(
      'click',
      (e) => {
        if (e.target.closest('#bExp')) {
          e.stopImmediatePropagation();
          e.preventDefault();
          openDesktopExport();
        }
      },
      true
    );
  }

  // Intercept modal close / Escape while desktop export runs
  XM.addEventListener(
    'click',
    (e) => {
      if (e.target === XM && desktopExp.running) {
        e.stopImmediatePropagation();
      }
    },
    true
  );
  const xClose = document.getElementById('xclose');
  if (xClose) {
    xClose.addEventListener(
      'click',
      (e) => {
        if (desktopExp.running) {
          e.stopImmediatePropagation();
          desktopExp.cancel = true;
          if (desktopExp.sessionId) {
            invoke('cancel_export_session', { sessionId: desktopExp.sessionId }).catch(() => {});
          }
        }
      },
      true
    );
  }
})();
