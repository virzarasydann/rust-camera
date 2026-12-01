# Prithalize Web Integration Guide (`https://prithalize.my.id`)

This guide explains how the Vue frontend on `https://prithalize.my.id` talks to the local Canon EOS 3000D HTTP bridge (`http://127.0.0.1:4001`) running on a Market Day booth laptop, while leaving remote webcam visitors unaffected.

## 1. Architecture Overview

```text
+-----------------------------------+       HTTPS        +----------------------------------+
| Home Linux Server                 | <----------------> | Market Day Laptop (Chrome/Edge)  |
| - Vue frontend (prithalize.my.id) |                    | - Browser opens prithalize.my.id |
| - NestJS API (/galleries/upload)  |                    | - Renders Live View & canvas     |
+-----------------------------------+                    +----------------------------------+
                                                                   |
                                                         HTTP loopback (127.0.0.1:4001)
                                                         CORS + Chrome Private Network Access
                                                                   v
                                                         +----------------------------------+
                                                         | prithalize-cam-desktop           |
                                                         | (or photobooth-cam serve)        |
                                                         | - Shared CameraCoordinator       |
                                                         | - USB PTP -> Canon EOS 3000D     |
                                                         +----------------------------------+
```

How both visitor types work with the same frontend deployment:

1. **Booth laptop with `prithalize-cam-desktop` running:** The browser probes `http://127.0.0.1:4001/status` on startup (with a short timeout). When the bridge answers, the UI offers a **Canon DSLR** source option alongside the webcam, streams Live View from `http://127.0.0.1:4001/live`, captures full 18MP (`5184x3456`) JPEGs via `POST /capture.jpg`, applies filters and templates on a `<canvas>`, and uploads the final image to `POST /galleries/upload` on `https://prithalize.my.id`.
2. **Remote online visitors without the desktop app:** The short-timeout probe to `http://127.0.0.1:4001/status` fails fast (connection refused or timeout). The frontend stays in standard browser webcam mode (`navigator.mediaDevices.getUserMedia`) automatically without errors or manual configuration.
3. **Loopback isolation:** The bridge binds only `127.0.0.1:4001`, never `0.0.0.0`. No SSH tunnels, VPNs, or port forwarding are required, and the camera is not exposed on public Wi-Fi.

## 2. Local HTTP Bridge API (`http://127.0.0.1:4001`)

| Method & Path | Success Response | Error Responses & Behavior |
|---|---|---|
| `GET /status` | `200 OK` JSON: `{ "camera": "connected" \| "not_connected" \| "claimed", "model": string \| null, "mode": "idle" \| "live" \| "capturing" \| null, "bridge_url": "http://127.0.0.1:4001", "error": string \| null }` | Returns current status immediately while Live View is active; probes USB when idle or disconnected. |
| `GET /live` | `200 OK` `multipart/x-mixed-replace; boundary=frame` MJPEG stream | Returns `503 Service Unavailable` JSON (`{ "error": ... }`) if no camera is connected on initial request. Existing `/live` streams stay open when a capture pauses and resumes Live View. |
| `GET /preview.jpg` | `200 OK` `image/jpeg` single Live View frame | Returns `409 Conflict` if a capture is currently running, `503 Service Unavailable` if disconnected. |
| `POST /capture` | `200 OK` JSON: `{ "id": string, "filename": string, "path": string, "url": string, "width": number, "height": number, "bytes": number }` | Pauses Live View, waits 600 ms for mirror settle, captures an 18MP JPEG to `captures/`, prunes `captures/` to the newest 50 files, and resumes Live View. Returns `409 Conflict` only if another capture is already running, or `503 Service Unavailable` if disconnected. |
| `POST /capture.jpg` | `200 OK` `image/jpeg` binary body with headers `X-Image-Width`, `X-Image-Height`, and `X-Capture-Filename` | Same capture flow as `POST /capture`, returning the JPEG bytes directly so the browser can decode them without a second fetch. |
| `GET /captures/:filename` | `200 OK` `image/jpeg` | Serves a retained file from `captures/`. Rejects invalid names, path traversal (`..`, `/`, `\`), non-`.jpg` extensions, or symlinks with `400 Bad Request`; returns `404 Not Found` if missing. |

### CORS and Chrome Private Network Access (PNA)

The bridge inspects the incoming `Origin` header on every request and `OPTIONS` preflight:

- **Default allowed origins:** `https://prithalize.my.id`, `https://www.prithalize.my.id`, `http://localhost`, `http://127.0.0.1`, and any port on `http://localhost:<port>` or `http://127.0.0.1:<port>`.
- **Extra origins:** Set `CAMERA_ALLOWED_ORIGINS` before launching the desktop app or CLI server (comma-separated, for example `CAMERA_ALLOWED_ORIGINS=https://staging.prithalize.my.id`).
- **Response headers for allowed origins:**
  - `Access-Control-Allow-Origin`: echoes the validated request origin
  - `Vary: Origin`
  - `Access-Control-Allow-Methods: GET, POST, OPTIONS`
  - `Access-Control-Allow-Headers: Content-Type`
  - `Access-Control-Expose-Headers: X-Image-Width, X-Image-Height, X-Capture-Filename`
  - `Access-Control-Allow-Private-Network: true`
- **Preflight (`OPTIONS`):** Responds with `204 No Content` and the headers above. Untrusted origins never receive `Access-Control-Allow-Origin`.

Because `https://prithalize.my.id` is served over HTTPS while `http://127.0.0.1:4001` is loopback HTTP, Chromium-based browsers (Chrome and Edge) enforce Private Network Access. When the page first calls `http://127.0.0.1:4001`, Chrome sends an `OPTIONS` preflight with `Access-Control-Request-Private-Network: true` and may display a one-time permission prompt asking whether `prithalize.my.id` may access devices on the local network. Clicking **Allow** saves that permission for the booth browser profile.

## 3. Browser Integration Example (`useCanonBridge.ts`)

Below is a self-contained TypeScript / Vue 3 composable you can adapt into the frontend (for example inside `LiveCamera.vue`) to detect the bridge, switch between Webcam and Canon DSLR, render `/live`, capture with `POST /capture.jpg`, draw onto a `<canvas>` for filters or templates, and upload to `POST /galleries/upload`.

```ts
import { computed, ref } from 'vue';

export type CameraSource = 'webcam' | 'canon';
export type BridgeCameraState = 'connected' | 'not_connected' | 'claimed';
export type BridgeMode = 'idle' | 'live' | 'capturing' | null;

export interface BridgeStatus {
  camera: BridgeCameraState;
  model: string | null;
  mode: BridgeMode;
  bridge_url: string;
  error: string | null;
}

export interface CapturedCanonPhoto {
  blob: Blob;
  width: number;
  height: number;
  filename: string;
}

const DEFAULT_BRIDGE_URL = 'http://127.0.0.1:4001';

export function useCanonBridge(bridgeUrl = DEFAULT_BRIDGE_URL) {
  const bridgeAvailable = ref(false);
  const bridgeStatus = ref<BridgeStatus | null>(null);
  const source = ref<CameraSource>('webcam');
  const isCapturing = ref(false);
  const lastError = ref<string | null>(null);

  const canonConnected = computed(
    () => bridgeAvailable.value && bridgeStatus.value?.camera === 'connected',
  );

  // Use directly as <img :src="liveStreamUrl" /> when source === 'canon'
  const liveStreamUrl = computed(() => `${bridgeUrl}/live`);

  async function probeStatus(timeoutMs = 1200): Promise<BridgeStatus | null> {
    const controller = new AbortController();
    const timer = window.setTimeout(() => controller.abort(), timeoutMs);
    try {
      const res = await fetch(`${bridgeUrl}/status`, {
        method: 'GET',
        signal: controller.signal,
      });
      if (!res.ok) {
        bridgeAvailable.value = false;
        bridgeStatus.value = null;
        return null;
      }
      const data = (await res.json()) as BridgeStatus;
      bridgeAvailable.value = true;
      bridgeStatus.value = data;
      lastError.value = data.error;
      return data;
    } catch {
      bridgeAvailable.value = false;
      bridgeStatus.value = null;
      if (source.value === 'canon') {
        source.value = 'webcam';
      }
      return null;
    } finally {
      window.clearTimeout(timer);
    }
  }

  function setCameraSource(nextSource: CameraSource) {
    if (nextSource === 'canon' && !canonConnected.value) {
      lastError.value = bridgeStatus.value?.error ?? 'Canon camera is not connected.';
      return;
    }
    lastError.value = null;
    source.value = nextSource;
  }

  async function captureCanonPhoto(): Promise<CapturedCanonPhoto> {
    isCapturing.value = true;
    lastError.value = null;
    try {
      const res = await fetch(`${bridgeUrl}/capture.jpg`, {
        method: 'POST',
      });
      if (!res.ok) {
        const errBody = await res.json().catch(() => null);
        const msg = errBody?.error ?? `Capture failed with HTTP ${res.status}`;
        throw new Error(msg);
      }

      const blob = await res.blob();
      const width = Number(res.headers.get('X-Image-Width') ?? 0);
      const height = Number(res.headers.get('X-Image-Height') ?? 0);
      const filename = res.headers.get('X-Capture-Filename') ?? 'capture.jpg';

      return { blob, width, height, filename };
    } catch (err) {
      lastError.value = err instanceof Error ? err.message : 'Canon capture failed';
      throw err;
    } finally {
      isCapturing.value = false;
    }
  }

  return {
    bridgeAvailable,
    bridgeStatus,
    canonConnected,
    source,
    isCapturing,
    lastError,
    liveStreamUrl,
    probeStatus,
    setCameraSource,
    captureCanonPhoto,
  };
}
```

### Rendering Filters/Templates and Uploading to `POST /galleries/upload`

The NestJS backend endpoint `POST /galleries/upload` expects `multipart/form-data` with:

- `file`: required image file (`jpg`, `jpeg`, `png`, or `webp`), maximum size `15 MB`
- `idUsers`: optional form field
- `idTemplates`: optional form field

Because `<img src="http://127.0.0.1:4001/live">` is used only for the operator/guest Live View preview and `POST /capture.jpg` returns an owned `Blob` via `fetch()`, drawing that `Blob` onto a `<canvas>` with `createImageBitmap(blob)` never taints the canvas and keeps the uploaded composite well under the `15 MB` limit:

```ts
export async function renderCanonShotAndUpload(
  photo: CapturedCanonPhoto,
  canvas: HTMLCanvasElement,
  applyFilterAndTemplate: (ctx: CanvasRenderingContext2D, bitmap: ImageBitmap) => void,
  uploadBaseUrl: string,
  options?: { idUsers?: string; idTemplates?: string; authToken?: string },
) {
  const bitmap = await createImageBitmap(photo.blob);
  try {
    const ctx = canvas.getContext('2d');
    if (!ctx) {
      throw new Error('Canvas 2D context unavailable');
    }
    applyFilterAndTemplate(ctx, bitmap);
  } finally {
    bitmap.close();
  }

  const finalBlob = await new Promise<Blob>((resolve, reject) => {
    canvas.toBlob(
      (blob) => (blob ? resolve(blob) : reject(new Error('Failed to encode final JPEG'))),
      'image/jpeg',
      0.92,
    );
  });

  const form = new FormData();
  form.append('file', finalBlob, photo.filename);
  if (options?.idUsers) {
    form.append('idUsers', options.idUsers);
  }
  if (options?.idTemplates) {
    form.append('idTemplates', options.idTemplates);
  }

  const headers: Record<string, string> = {};
  if (options?.authToken) {
    headers.Authorization = `Bearer ${options.authToken}`;
  }

  const uploadRes = await fetch(`${uploadBaseUrl}/galleries/upload`, {
    method: 'POST',
    headers,
    body: form,
  });
  if (!uploadRes.ok) {
    throw new Error(`Gallery upload failed with HTTP ${uploadRes.status}`);
  }
  return uploadRes.json();
}
```

Minimal template markup in `LiveCamera.vue`:

```html
<!-- Probe on mount and allow switching when canonConnected is true -->
<img
  v-if="source === 'canon'"
  :src="liveStreamUrl"
  alt="Canon EOS 3000D Live View"
  class="camera-preview"
/>
<video
  v-else
  ref="webcamVideoRef"
  autoplay
  playsinline
  muted
  class="camera-preview"
/>
```

## 4. Market Day Operator Checklist

1. **Home Linux host (`https://prithalize.my.id`)**
   - Verify the Vue frontend and NestJS backend are running and `POST /galleries/upload` is reachable from the Market Day laptop.
2. **Booth laptop (Windows)**
   - Install `PrithalizeCam-Setup-x64.exe` from GitHub Releases (or extract the portable `.zip`). No Zadig driver replacement is required; the app uses Windows native WPD plug-and-play and automatically falls back to WinUSB if already installed.
   - Confirm Canon EOS Utility, Windows Photos, or any other camera tool is closed before starting the bridge.
   - Plug in the Canon EOS 3000D with a USB Mini-B cable and switch the camera on.
   - Set the camera mode dial to `P`, `Av`, `Tv`, or `M` (still shooting is invalid in Movie mode) and keep camera Wi-Fi disabled.
   - Launch **Prithalize Cam** (`prithalize-cam-desktop.exe`) and click **Start Bridge**.
   - Confirm the status shows `Canon EOS 3000D`, Live View appears in the studio window, and one **Test 18MP Capture** succeeds.
3. **Browser (`Chrome` or `Edge`)**
   - Open `https://prithalize.my.id`.
   - If Chrome or Edge shows a local network access prompt for `127.0.0.1`, click **Allow**.
   - Switch the camera source to **Canon DSLR**, confirm Live View loads in the browser, and run one test capture + gallery upload before guests arrive.
