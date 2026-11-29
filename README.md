# Telemetry Studio

Turn GPX, Google Maps Timeline JSON, and CSV route data into customizable telemetry video overlays — available both as a **zero-install Web App** and as a **Native Rust Desktop App** for **Windows, Linux, and macOS**.

## Project Structure

- `workingtelemetrymaker (3) (2).html` — Original standalone Telemetry Studio Web App (untouched).
- `site/` — Product website (`site/index.html`) + Web App (`site/app.html`) ready for GitHub Pages.
- `desktop/` — Native Rust desktop app built with **Tauri v2**, **wgpu** (GPU compute shaders), **Rayon** (multi-core CPU rasterization), **resvg**, and hardware/native H.264/VP9/PNG-ZIP encoding.
- `.github/workflows/build.yml` — Automated GitHub Actions builds for Windows, Linux, and macOS + GitHub Pages deployment.

## Compute Power Selection (Desktop)

The Rust desktop app automatically detects your CPU cores/threads, GPU (`DirectX 12`, `Vulkan`, `Metal`), and hardware video encoders (`NVENC`, `AMF`, `QuickSync`, `VideoToolbox`, plus built-in Rust H.264), defaulting to the fastest **Auto · Best** profile. You can also adjust your compute profile (`Maximum`, `High`, `Balanced`, `Eco`, `CPU Only`) or thread count inside **Canvas → Compute & Hardware** or the **Export** dialog.

## Local Development

```bash
cd desktop
npx --yes @tauri-apps/cli@2 dev
```

To build a release installer locally:

```bash
cd desktop
npx --yes @tauri-apps/cli@2 build
```
