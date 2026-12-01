# Task 7 Handoff: NestJS integration

Date: 2026-11-29. Camera-rust Tasks 0-6 complete and reviewed. Task 7 lives in the
web-photobooth backend repo, not in camera-rust, so it cannot be done from this repo.

## What the Rust host provides (Task 6, verified on laptop, no camera yet)

- Binary: photobooth-cam serve, or camera-server binary. Binds 127.0.0.1:4001.
- GET /status -> {camera, model, mode} where mode is server activity
  (idle / live / capturing), NOT the camera dial position.
- POST /capture -> {path, width, height, bytes}. 18MP still, 5184x3456 expected.
  No camera -> 503. Second capture / capture while streaming -> 409.
- GET /preview.jpg -> one Live View frame, image/jpeg.
- GET /live -> multipart/x-mixed-replace; boundary=frame, image/jpeg per part.
- Capture files are written to a relative path captures/capture-<millis>.jpg,
  relative to the server process working directory. Canonicalize it in NestJS
  before saving, do not trust the returned path as absolute.
- /status reports the cached open camera and never re-probes. Do not treat
  "connected" as proof the camera is still attached.

## What to do in the NestJS backend

1. Replace the CameraDriver body with a fetch to the Rust host:
   fetch('http://127.0.0.1:4001/capture', {method: 'POST'})
   No direct gphoto2 or digiCamControl call in NestJS.
2. Save the returned file to Gallery via Prisma, as before.
3. Test: POST /capture end-to-end on the Linux laptop with the 3000D
   connected via USB Mini-B, dial in a photo mode, Wi-Fi off, Rust host
   running. Expected: Gallery entry created, photo is 18MP, no AF box.
4. Commit in the photobooth repo:
   git commit -m "feat(photobooth): use Rust camera host for capture"

## Still open before this test can pass on hardware

- Task 0 Q1 PID, Q3 capture, Q5 download opcode 0x1009 vs 0x9104,
  Q4/Q6/Q7 Live View frame size and fps. All parked in
  docs/RESEARCH-PTP-3000D.md at the top, with exact gphoto2 commands.
- Task 8 cross-platform test (Linux, macOS, Windows with Zadig) is separate
  and also needs the user. Windows path is broken by design before Task 2
  fix round 1; that fix is in, but Windows was never run.
