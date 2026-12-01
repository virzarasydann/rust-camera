# PTP Research - Canon EOS 3000D

Date: 2026-11-29, hardware answers measured 2026-11-30
Status: **Hardware answers below are MEASURED on the user's Linux laptop
with a real 3000D connected via USB Mini-B (gphoto2 2.5.32, libgphoto2
2.5.33).** Items not listed as measured remain TO-VERIFY.

## HARDWARE ANSWERS - MEASURED 2026-11-30

- Q1 PID: **0x32d9** (VID 0x04a9). Log line: `Looking for USB device
  (vendor 0x4a9, product 0x32d9)... found.` Task 2 rule is now lifted:
  the PID may be used, but note libgphoto2 labels this ID 'Canon EOS
  4000D' while DeviceInfo reports model 'Canon EOS 3000D'.
- Q2 Auto-detect name: `Canon EOS 4000D` on `usb:001,007`. The name is
  libgphoto2's label for PID 0x32d9, not the camera's real model.
  `--summary` confirms Model: Canon EOS 3000D, Version 3-1.0.0,
  Serial 44f023f0c4b64e88b3a690c25b9aa56, Battery 100%, SD 30 GB.
- Q3 Capture works and is 18 MP: **YES. File 5184x3456, 3,099,666 bytes.**
  Command used: `gphoto2 --capture-image-and-download --filename
  /home/virza/capture-test.jpg`. Camera was in RAW+JPEG mode, so it
  also produced a CR2 (handle 0x3004dfc1, ~21 MB); the CR2 download
  failed only on an interactive overwrite prompt, not a protocol error.
- Q4 Preview works and frame size: **YES. Frame 1056x704, 225,338
  bytes, valid JPEG.** The 1056x704 analogy is now MEASURED, not assumed.
  Frame was black (lens cap on or dark room).
- Q5 Download opcode: **NEITHER 0x1009 nor 0x9104. libgphoto2 downloads
  with GetPartialObject 0x101b in 1 MB chunks, then EOS_TransferComplete
  0x9117.** JPEG handle 0x3004dfc2: chunks at 0x0, 0x100000, 0x200000
  (last 0xf4c12), total 0x2f4c12 = 3,099,666 bytes. DeviceInfo lists
  0x9104 as EOS_GetObject, but it is NOT used for the download.
- Q6 NotReady behaviour: **YES, 4 retries.** GetViewFinderData 0x9153
  params (0x200000, 0x0, 0x0) returned NotReady 0xA102 four times,
  5th attempt succeeded. Each attempt is preceded by EOS_GetEvent
  0x9116. Task 4's 20-attempt budget covers this.
- Q7 Frame rate: still TO-VERIFY (single preview only, no 10 s run).
- Q8 PTP mode: camera detected, no mode problem.

## CAPTURE SEQUENCE - MEASURED, CORRECTS TASK 3

libgphoto2's real shutter sequence on this camera does NOT use
InitiateCapture 0x100E. It uses:
`SetRemoteMode 0x9114 (0x1)` -> `SetEventMode 0x9115 (0x1)` ->
`EOS_SetRequestOLCInfoGroup 0x913d (0x1fff)` ->
`EOS_RequestDevicePropValue 0x9127` for 0xd115, 0xd1d0, 0xd1d1, 0xd1af ->
`EOS_GetDeviceInfoEx 0x9108` -> `SetDevicePropValueEx 0x9110` ->
`EOS_PCHDDCapacity 0x911a (0xfffffff, 0x1000, 0x1)` ->
`EOS_RemoteReleaseOn 0x9128 (0x1, 0x0)` -> `EOS_RemoteReleaseOn 0x9128
(0x2, 0x0)` -> `EOS_RemoteReleaseOff 0x9129 (0x2)` ->
`EOS_RemoteReleaseOff 0x9129 (0x1)` -> poll `EOS_GetEvent 0x9116`
until the new object appears -> download with `GetPartialObject
0x101b` -> `EOS_TransferComplete 0x9117 (handle)`.
**Task 3 as built (InitiateCapture 0x100E + GetObject 0x1009) does not
match this sequence and must be reworked.**

## LIVE VIEW SEQUENCE - MEASURED, CORRECTS TASK 4

gphoto2 sends NO InitiateViewfinder 0x9151. Preview is:
`SetDevicePropValueEx 0x9110` (init) -> loop `EOS_GetEvent 0x9116`
-> `GetViewFinderData 0x9153 (0x200000, 0x0, 0x0)` -> retry on
NotReady 0xA102 -> frame is a JPEG in a multi-part header
(first part len 225346 type 1). After preview: `EOS_AfCancel 0x9160`,
`SetDevicePropValueEx 0x9110`, `SetRemoteMode 0x9114 (0x0)` then
`(0x1)`, `SetEventMode 0x9115 (0x0)`, `SetRemoteMode 0x9114 (0x1)`,
`CloseSession 0x1003`. 0x9154 is EOS_DoAf, 0x9155 is EOS_DriveLens.
**Task 4 as built (0x9151 start) does not match this sequence and
must be reworked.** The 0xD1B0 property step was not observed in
either log; it remains emulator-derived, unconfirmed.

## REWORK HARDWARE RUNS - 2026-11-30 (Task 3 rework)

First hardware run of the reworked capture (RemoteRelease sequence):
FAILED after the full 15 s poll budget with "capture produced no new
object on the camera", and `gphoto2 --list-files` afterwards showed
no new file on the card (latest file 13 h old). The shutter did NOT
fire. Difference from libgphoto2: the rework sent RemoteReleaseOn
(1, 0) and (2, 0) back-to-back; libgphoto2 polls EOS_GetEvent for
~176 ms between them. Fix applied: 2 x GetEvent poll + 100 ms sleep
between half-press and full-press.

Second hardware run: FAILED with `Usb("Operation timed out")` after
20.33 s. Afterwards the camera stopped answering PTP entirely:
`gphoto2 --summary` also fails with "PTP Timeout", although
`gphoto2 --auto-detect` still lists it on usb:001,007. Suspect the
camera is stuck mid-exposure / mid-write from the second run (dark
scene, possible long shutter) or its PTP state machine is wedged.
Recovery needed from the user: check the camera LCD, and power-cycle
the camera (off/on, or unplug/replug USB) before the next hardware
run. Do NOT keep hammering it while it is unresponsive.

Fix round 1 hardware run (2026-11-30, after power-cycle, AF settle
wait + full-press retry on Device Busy): FAILED in 30.19 s. Trace:
setup OK, handles before 311, half-press (1, 0) OK, AF settle budget
used (queue never quiet), full-press (2, 0) Device Busy, retry 1/3,
AF settle budget used again, retry 2 succeeded, release-off sent,
30 polls, no new handles. `gphoto2 --list-files` afterwards: 308
files, latest ~13 h old, no new file. Conclusion: the retry works,
but the shutter still does not fire. Leading hypothesis is now
AF-no-lock (dark scene / lens cap, AF hunting continuously, event
queue never quiet), NOT the missing preamble: every setup and
release call succeeded, so the failure is at fire time. Secondary
hypothesis: a very long exposure outlasting the 15 s poll budget.
Next step needs the user: lens cap off / light / MF, then re-run.

Hardware run 5 (2026-11-30, JPEG-only, lens MF, bright room,
dial P): FAILED with `Usb("Operation timed out")` after 42.46 s.
Trace: setup OK, handles before 123 (user deleted files from the
card via a reader), half-press (1, 0) OK, AF settle budget used
(queue never quiet), full-press (2, 0) HUNG, no retry line (a USB
timeout is not Ptp 0x2019, so the retry loop did not trigger).
Afterwards the camera was PTP-dead again (`gphoto2 --summary`
PTP Timeout); a user power-cycle is needed before the next run.
This run rules out the AF-no-lock / dark-scene / RAW hypotheses:
bright room, MF, JPEG-only, and the failure is a hang at
full-press, not Device Busy or a silent no-fire. That triggers
the preamble finding from the rework review: the pre-release
preamble (GetStorageIDs 0x1004 x2, EOS_GetObjectInfoEx 0x9109 x2,
second SetRemoteMode / SetEventMode, GetDeviceInfo again,
EOS_GetStorageIDs 0x9101, EOS_GetStorageInfo 0x9102) is added by
fix round 2, in the measured log order, before the half-press.

Hardware run 6 (2026-11-30, fix round 2 code with preamble,
after user power-cycle, JPEG-only, lens MF, bright room, dial
P): FAILED, no hang. Setup passed (including preamble),
half-press (1, 0) passed, full-press (2, 0) returned OK,
release-off sent, but 30 polls found 0 new handles and no file
was produced; the camera stayed responsive afterwards. IMG_4303.JPG
on the card is NOT from run 6: the camera clock is ~19 min fast
(proven: capture-test.jpg EXIF 07:17:12 vs real capture ~06:58),
so IMG_4303 was taken ~08:05 real, before run 6 (~08:24 real).
A `gphoto2 --capture-image-and-download` control run AFTER run 6
WORKED (/capt0000.jpg created, downloaded, deleted). The camera
fires fine via libgphoto2 in its current state; the difference
is definitively in our sequence. New prime suspect: timing. Our
code holds the half-press for a 2 s AF quiet-wait (the event
queue never goes quiet, so the full 2 s budget is always burnt)
while libgphoto2 polls GetEvent for only ~176 ms between (1, 0)
and (2, 0). Fix round 3 replaces the 2 s wait with libgphoto2's
exact short pattern.

Hardware run 7 (2026-11-30, fix round 3 code, 3 x GetEvent poll
with ~60 ms gaps between half-press and full-press): FAILED in
18.09 s. Trace: setup passed (including preamble), handles
before 123, half-press (1, 0) OK, inter-release polls logged
`[000c, 0000, c18b, 0000, 0000, 0000, 0010, 0000]` then
`[0008, 0000, 0000, 0000]` twice, full-press (2, 0) returned OK
(no Device Busy, no retry), release-off (2) and (1) sent, 30
polls found 0 new handles. Camera stayed responsive afterwards
(`gphoto2 --auto-detect` still lists it). The timing hypothesis
is now disproven: with libgphoto2's exact inter-release timing
the camera still ACKs the release commands but never fires.
Two new facts from this run: (a) the inter-release polls show
poll 0 carries a real event while polls 1-2 carry only an 8-byte
header (`0008 0000 0000 0000`), i.e. effectively no events, so
the old 2 s quiet-wait's "queue never quiet" was an artefact of
counting any non-empty GetEvent payload (even a header-only one)
as busy, not AF hunting; (b) `object_handles()` queries storage
0xFFFFFFFF (all storages), so a produced object could not hide
on an unqueried storage. Remaining differences vs libgphoto2:
no GetEvent poll between the full-press (2, 0) and ReleaseOff
(2)/(1) (libgphoto2 interleaves polls there), and ReleaseOff
(2)/(1) sent back-to-back instead of ~10 ms apart; also still
unverified from the raw debug log is the exact 0x9110
SetDevicePropValueEx value sent before a capture. Next step is
a fresh `gphoto2 --debug` capture to compare byte-for-byte
against our sequence, or the inter-release-poll / release-off
gap fix above.

Hardware run 8 (2026-11-30, fix round 4 code, literal
transcription of the fresh control3 log: 2x GetEvent drains
after OLC group, GetDeviceInfoEx, PCHDDCapacity, and
GetStorageInfo; ~1 s idle with no requests after the
half-press, then 2x GetEvent; ~25 ms, 1x GetEvent,
ReleaseOff (2), ~5 ms, 1x GetEvent, ReleaseOff (1)): FAILED
in 16.98 s. Trace: all setup drains ran, each first drain
carrying a real property event (0xc18b/0xc189, properties
0xd115, 0xd11b) and the second drain header-only; handles
before 123; half-press (1, 0) OK; ~1 s idle; inter-release
drain 0 `[0010, 0000, c189, 0000, d102, 0000, 0055, 0000]`,
drain 1 header-only; full-press (2, 0) returned OK (no
Device Busy, no retry); release-off interleaving ran with
release-off-1 drain 0 carrying the IDENTICAL 0xd102 / 0x55
event; 30 polls found 0 new handles. Camera stayed
responsive afterwards (`gphoto2 --auto-detect` still lists
it, usb:001,024). Conclusion: the literal transcription
also fails, so the difference is NOT in the PTP command
sequence. Opcodes, params, order, drains, idle, and
interleaving now all match the fresh log. Remaining
candidates are below the command-sequence level: USB
transport differences (transaction IDs, data-phase reads,
response handling), GetEvent parameters (libgphoto2 may send
params, we send none), or session-init differences. The
next step is a USB-packet-level comparison (usbmon) of our
traffic vs libgphoto2's, not another reordering of the same
commands. The ~1 s gap's cause is still unknown.

Hardware run 9 (2026-11-30, fix round 5 code, PTP transaction
IDs now starting at 0 like libgphoto2, everything else the
round 4 literal transcription): FAILED in 16.97 s. Trace:
same setup drains (olc 0 `[0010, 0000, c189, 0000, d105,
0000, 0000, 0000]`, device-info-ex 0 0xd115 / 0x4c00,
pchdd-capacity 0 0xd11b / 0x2a512, storage-info both
header-only); handles before 123; half-press (1, 0) OK; ~1 s
idle; inter-release drain 0 `[0010, 0000, c189, 0000, d102,
0000, 0058, 0000]` (0xd102 value 0x58 this run, vs 0x55 in
run 8), drain 1 header-only; full-press (2, 0) returned OK
(no Device Busy, no retry); release-off interleaving ran
with release-off-1 drain 0 carrying 0xd102 / 0x55 again; 30
polls found 0 new handles. Camera stayed responsive
afterwards (`gphoto2 --auto-detect` still lists it,
usb:001,024). Conclusion: the transaction-ID hypothesis is
also disproven. All five fix rounds are now exhausted: 2 s AF
settle, preamble, 180 ms inter-release timing, literal
transcription, transaction IDs starting at 0. The difference
between our code and libgphoto2 is NOT in the PTP command
sequence, the opcode params, the payload bytes, or the
transaction IDs. Remaining candidate: a USB-packet-level
difference (usbmon comparison of our traffic vs
libgphoto2's, needs the user on the laptop), or a
session-init difference not yet compared. No further fix
round is proposed here; the coordinator decides.

Hardware run 10 (2026-11-30, fix round 6 code, interrupt IN
endpoint 0x83 armed by a reader thread for the whole session,
after the user plugged the camera back in, dial P, lens MF,
JPEG-only, bright room): FAILED in 17.16 s. Trace: `[usb]
interrupt IN endpoint 0x83 armed`, same setup drains
(olc 0 0xd105, device-info-ex 0 0xd115 / 0x4c00,
pchdd-capacity 0 0xd11b, storage-info both header-only);
handles before 124; half-press (1, 0) OK; ~1 s idle;
inter-release drain 0 `[0010, 0000, c189, 0000, d11b,
0000, 12a5, 0002]` (0xd11b this run, where runs 8-9 showed
0xd102 / 0x55 and 0x58); full-press (2, 0) returned OK (no
Device Busy, no retry); release-off interleaving ran with
release-off-1 drain 0 `[000c, 0000, c18b, 0000, 0001,
0000, 0010, 0000]`; 30 polls found 0 new handles. Camera
stayed responsive afterwards (`gphoto2 --auto-detect`
still lists it, usb:002,005). Conclusion: the interrupt
hypothesis is also disproven. All six fix rounds are now
exhausted and every verified difference from the debug
logs is eliminated (opcodes, params, payload bytes, order,
drains, idle, transaction IDs, interrupt transfers). The
shutter has never fired with this code in 10 hardware runs.
Remaining candidate: a USB-packet-level difference
(usbmon comparison, needs the user on the laptop with
sudo), or a session-init difference not yet compared. No
further fix round is proposed; the coordinator decides.

Hardware runs 11-12 (2026-11-30 evening, coordinator re-tests,
HEAD d87df00, dial P, lens MF, JPEG-only, bright room): run 11
(Live View OFF) FAILED in 17.16 s, 0 new handles in 30 polls,
handles before 124, 0xd102 event value 0x4b; immediate
post-test list still 121 files, latest IMG_4304. Run 12
(Live View ON) FAILED in 27.80 s: first full-press returned
Device Busy, retry 1/3 succeeded after another ~1 s idle +
drains, 0 new handles in 30 polls; immediate post-test list
still 121 files. Live View makes the camera busier, not
better. Delayed re-list minutes after run 12: still 121
files, no late file from run 11 or 12. Only run 9 ever
produced a file (IMG_4304).

Hardware run 13 (2026-11-30 evening, fix round 7 code,
interrupt arming reverted, Live View OFF, dial P, lens MF,
JPEG-only, bright room): FAILED in 17.02 s. Trace: NO `[usb]
interrupt IN endpoint` line (revert confirmed), same setup
drains (olc 0 0xd105, device-info-ex 0 0xd115 / 0x4c00,
pchdd-capacity 0 0xd11b, storage-info both header-only);
handles before 124; half-press (1, 0) OK; ~1 s idle;
inter-release drain 0 and release-off-1 drain 0 both
`[0010, 0000, c189, 0000, d102, 0000, 0048, 0000]` (0xd102 /
0x48 this run, vs 0x55 run 8, 0x58 run 9, 0x4b run 11);
full-press (2, 0) returned OK (no Device Busy, no retry);
release-off interleaving ran; 30 polls found 0 new handles.
Post-test `gphoto2 --list-files`: still 121 files, latest
IMG_4304, no new file from this run. Conclusion: the
interrupt-thread hypothesis is also disproven — without the
reader thread the shutter still does not fire. Run 9's
IMG_4304 remains the only file our code ever produced, and
it did not reproduce in runs 10-13. Remaining candidate: a
USB-packet-level difference (usbmon comparison, needs the
user on the laptop with sudo). No further fix round is
proposed; the coordinator decides.

Hardware runs 14-16 (2026-11-30 evening, 3x repeat race
check, HEAD 9033c48): run 14 FAILED (handles before 124);
runs 15/16 reported PASS but the card still had 121 files,
latest IMG_4304 — the PASS was the test's skip path
(`Camera::open()` failing returns early and passes), not a
real capture. The laptop battery died before the card could
be verified. Hardware run 17 (usbmon comparison, same HEAD):
FAILED in 28.01 s, 0 new handles, full-press 10.0 s Device
Busy 0x2019. The usbmon diff found the PTP streams
byte-identical through setup; the only pre-release command
difference was our GetObjectHandles snapshot immediately
before the half-press, and the key finding was timing:
libgphoto2's half-press answers OK in 1.39 s, ours in
<200 ms; libgphoto2's full-press answers OK in <19 ms.
Full report: `.superpowers/sdd/2026-11-29-camera-rust/usbmon-comparison.md`.

Hardware run 18 (2026-11-30 evening, fix round 8 code,
GetObjectHandles baseline moved to the start of the
capture, Live View OFF, dial P, lens MF, JPEG-only, bright
room): FAILED in 17.44 s. Trace: snapshot handles before
124 (now first, before setup, as intended); same setup
drains (olc 0 0xd105, device-info-ex 0 0xd115 / 0x4c00,
pchdd-capacity 0 0xd11b, storage-info both header-only);
half-press (1, 0) answered in 442 ms (up from <200 ms in
run 17, still far from libgphoto2's 1.39 s); ~1 s idle;
inter-release drain 0 `[0010, 0000, c189, 0000, d102,
0000, 0055, 0000]` (0xd102 / 0x55, same as run 8 and the
gphoto2 capture); full-press (2, 0) answered OK in 9 ms
(no Device Busy, no retry — matching libgphoto2's <19 ms,
vs 10.0 s Device Busy in run 17); release-off
interleaving ran with release-off-1 drain 0 `[000c, 0000,
c18b, 0000, 0001, 0000, 0010, 0000]` (same as run 10); 30
polls found 0 new handles. Post-test `gphoto2
--list-files`: still 121 files, latest IMG_4304, no new
file from this run. Conclusion: the pre-release snapshot
hypothesis is DISPROVEN as the cause — removing it fixed
the full-press Device Busy but the camera still never
fires, and the half-press still does not take the ~1.4 s
of work libgphoto2's does. The shutter has now never
fired with this code in 18 hardware runs except once
(run 9, IMG_4304, never reproduced). Remaining
candidates from the usbmon report: the bulk IN read size
(1024 bytes libgphoto2 vs 65536 ours, unlikely for a
12-byte response) or an unobserved camera-state
difference. No further fix round is proposed; the
coordinator decides.

## HARDWARE FOLLOW-UP - DO NOT PROCEED TO TASK 2/4 UNTIL ANSWERED

The 8 open questions below are parked as explicit follow-up to be run
by the user on the Linux laptop, camera connected via USB Mini-B,
dial in a photo mode, Wi-Fi off. Task 2 and Task 4 must not be built
on the guesses in this doc. Run each command, record the exact output
in this doc, then unpark the matching question.

- Q1 PID. Commands:
  ```bash
  lsusb
  lsusb -d 04a9:
  gphoto2 --auto-detect
  ```
  Answer: the exact `04a9:XXXX` line.
  Task 2 rule: do not hard-code a PID until question 1 is answered.
- Q2 Auto-detect name. Command: `gphoto2 --auto-detect`
  Answer: the exact name string shown, or the generic name if any.
- Q3 Capture works and is 18 MP. Commands:
  ```bash
  gphoto2 --capture-image-and-download --filename /tmp/test-3000d.jpg
  file /tmp/test-3000d.jpg
  ```
  Answer: does the file exist, and is it 5184 x 3456?
- Q4 Preview works and frame size. Commands:
  ```bash
  gphoto2 --capture-preview --filename /tmp/preview-3000d.jpg
  file /tmp/preview-3000d.jpg
  ```
  Answer: does preview work, and what is the frame size?
  Task 4 rule: do not default to 1056x704 until questions 4 and 7
  are answered.
- Q5 Download opcode. Commands:
  ```bash
  gphoto2 --debug --debug-logfile /tmp/gphoto-capture.log --capture-image-and-download --filename /tmp/test-3000d.jpg
  grep -i -E "0x1009|0x9104|GetObject" /tmp/gphoto-capture.log
  ```
  Answer: standard GetObject 0x1009 or EOS_GetObject 0x9104?
- Q6 NotReady behaviour. Commands:
  ```bash
  gphoto2 --debug --debug-logfile /tmp/gphoto-preview.log --capture-preview --filename /tmp/preview-3000d.jpg
  grep -i -E "0xA102|NotReady" /tmp/gphoto-preview.log
  ```
  Answer: does GetViewFinderData return NotReady at first, and how
  many retries are needed?
- Q7 Live-view frame rate. Commands:
  ```bash
  time gphoto2 --capture-preview --filename /tmp/preview-3000d.jpg
  gphoto2 --capture-movie --stdout | head -c 200000 > /tmp/movie.mjpeg
  ```
  Answer: measured frames per second over 10 seconds, not assumed.
- Q8 PTP mode. Command: `gphoto2 --auto-detect`
  Answer: if it finds nothing, check Wi-Fi off and the camera
  communication settings, then re-run the command.

## Camera identity (VERIFIED from Canon specs)

- Model: Canon EOS 3000D / EOS Rebel T100
- Sensor: 18.0 MP APS-C CMOS, 5184 x 3456 at Large JPEG (3:2)
- Processor: DIGIC 4+
- USB: Mini-B (USB 2.0), PTP. Not USB-C, not Micro USB.
- HDMI: Mini HDMI Type C (separate path, already working for preview).
- Mode dial: still capture requires a photo mode (P / Av / Tv / M / Auto).
  Still image shooting is invalid in Movie mode (Canon manual).
- Live View: Live View shooting in photo mode is a still-shooting mode,
  separate from Movie shooting. The shutter still works there.

## USB identity

- VID: `0x04a9` - Canon, Inc. VERIFIED, from many sources including
  `lsusb` output for Canon cameras and the USB ID database.
- PID: **TO-VERIFY. Do not hard-code a PID yet.**
  Task 2 rule: do not hard-code a PID until question 1 is answered.
  - `0x32d1` is **NOT** the 3000D. DeviceHunt / usb.ids list
    `04a9:32d1` as EOS M100. Using it would open the wrong camera.
  - `0x32f5` was seen in a 2022 dmesg for an unidentified Canon
    (`idVendor=04a9, idProduct=32f5`), with no model name attached.
    Do not use it either.
  - No 3000D / 4000D / Rebel T100 entry was found in the public
    usb.ids listing checked on 2026-11-29.
  - libgphoto2 2.5.20 release notes say "new IDs added: Canon EOS M50,
    4000D", and a gphoto-devel reply on the EOS 4000D says "Due to the
    generic EOS support it will likely already work with current
    libgphoto2 releases." That means detection may work through the
    generic EOS / ptp2 driver even without a named 3000D entry.
    It does not give us a PID.

### How to verify PID (user, Linux laptop, camera on, USB Mini-B)

```bash
lsusb
lsusb -d 04a9:
lsusb -v -d 04a9:XXXX   # replace XXXX with the PID lsusb reports
gphoto2 --auto-detect
```

Record the exact `04a9:XXXX` line and the `gphoto2 --auto-detect` output
in this doc, then update Task 2 (`Camera::open`) with that PID.
Also record: interface class (expect 6 Imaging, subclass 1 Still Image
Capture, protocol 1 PTP), number of endpoints (expect 3: bulk IN,
bulk OUT, interrupt IN), and bcdUSB (expect 2.00).

## gphoto2 - Step 1: auto-detect (TO-VERIFY)

```bash
sudo apt install gphoto2
gphoto2 --auto-detect
gphoto2 --summary
gphoto2 --list-all-config > /tmp/config-3000d.txt
```

Expected (unverified): a line like `Canon EOS 3000D  usb:001,00X`.
If it shows another name (for example a generic EOS name), record the
exact string - Task 2 must match on VID/PID, not on the model string.

## gphoto2 - Step 2: capture and preview (TO-VERIFY)

Dial in a photo mode first (P is the safest first test). Wi-Fi off.

```bash
gphoto2 --capture-image-and-download --filename /tmp/test-3000d.jpg
gphoto2 --capture-preview --filename /tmp/preview-3000d.jpg
ls -l /tmp/test-3000d.jpg /tmp/preview-3000d.jpg
file /tmp/test-3000d.jpg /tmp/preview-3000d.jpg
```

Expected (unverified):
- `/tmp/test-3000d.jpg` exists, JPEG, 5184 x 3456, several MB.
- `/tmp/preview-3000d.jpg` exists, JPEG, live-view frame size
  (see Live View section below).

If `--capture-preview` returns `Operation not supported`, that is a real
result, not a failure to report: some older Canon Rebels only expose
preview over the proprietary protocol. Record it verbatim and fall back
to `--capture-movie` for the frame test (see below).

## gphoto2 - Step 3: PTP opcodes used (TO-VERIFY on hardware)

Run one capture and one live-view frame with debug logging, then grep
the log for the opcodes sent:

```bash
gphoto2 --debug --debug-logfile /tmp/gphoto-capture.log \
  --capture-image-and-download --filename /tmp/test-3000d.jpg
gphoto2 --debug --debug-logfile /tmp/gphoto-preview.log \
  --capture-preview --filename /tmp/preview-3000d.jpg
```

For a USB-level trace, use Wireshark with usbmon on Linux, or
`usbmon` directly, capturing one capture and one live-view frame.
Record the opcode sequence in this doc. The table below is what to
look for, not what was observed.

## PTP standard opcodes (VERIFIED from ISO 15740 sources)

Sources: Wireshark `packet-ptpip.h`, libgphoto2 `ptp.h`
(`raw.githubusercontent.com/alexdu/piggyphoto/master/piggyphoto/ptp.h`),
and the PTP protocol reference. These are standard, not Canon-specific.

| Opcode | Name | Use here |
|---|---|---|
| 0x1001 | GetDeviceInfo | Capabilities, manufacturer, model |
| 0x1002 | OpenSession | Start PTP session (SessionID 1) |
| 0x1003 | CloseSession | End PTP session |
| 0x1004 | GetStorageIDs | Storage enumeration |
| 0x1005 | GetStorageInfo | Storage capacity / free space |
| 0x1006 | GetNumObjects | Count objects in storage |
| 0x1007 | GetObjectHandles | List object handles |
| 0x1008 | GetObjectInfo | Metadata for one object |
| 0x1009 | GetObject | Download object data |
| 0x100A | GetThumb | Download thumbnail |
| 0x100B | DeleteObject | Remove an object |
| 0x100E | InitiateCapture | Trigger camera capture |
| 0x1014 | GetDevicePropDesc | Descriptor for a device property |
| 0x1015 | GetDevicePropValue | Current value of a device property |
| 0x101B | GetPartialObject | Range-based download |
| 0x101C | InitiateOpenCapture | Start open capture (not used here) |

PTP container on USB bulk: 12-byte header (length, type, code,
transaction ID, little-endian), type 1 = command, 2 = data,
3 = response. Confirmed in libgphoto2 `camlibs/ptp2/usb.c`
(`ptp_usb_sendreq`, `ptp_usb_getdata`).

## Canon EOS vendor opcodes (VERIFIED as existing in the EOS range, TO-VERIFY as used by the 3000D)

Sources: Wireshark `packet-ptpip.h` (Canon EOS opcodes 0x9101-0x91FF)
and the vcam Canon EOS emulation reference. These opcodes exist in
the EOS protocol family. Whether the 3000D uses each one, and with
which parameters, must be confirmed from the `--debug` log above.

| Opcode | Name | Use here |
|---|---|---|
| 0x9101 | EOS_GetStorageIDs | EOS storage enumeration |
| 0x9104 | EOS_GetObject | EOS download (cf. standard 0x1009) |
| 0x9109 | EOS_GetObjectInfoEx | Extended object info |
| 0x9113 | EOS_GetRemoteMode | Get remote control mode |
| 0x9114 | EOS_SetRemoteMode | Set remote control mode (param 1 = 1 to enable) |
| 0x9115 | EOS_SetEventMode | Set event mode |
| 0x9116 | EOS_GetEvent | Poll for events (ObjectAdded, CaptureComplete) |
| 0x9151 | EOS_InitiateViewfinder | Start live view |
| 0x9152 | EOS_TerminateViewfinder | Stop live view |
| 0x9153 | EOS_GetViewFinderData | Get one live-view frame (JPEG) |
| 0x9154 | EOS_DoAf | Autofocus during live view |

Correction to an earlier claim in this project: **0x9114 is
SetRemoteMode, not the capture command.** Capture is the standard
`InitiateCapture` 0x100E. Do not send 0x9114 expecting a shutter fire.

### Expected capture sequence (TO-VERIFY)

1. OpenSession (0x1002)
2. SetRemoteMode (0x9114, param 1)
3. SetEventMode (0x9115, param 1)
4. InitiateCapture (0x100E, storageID, format code)
5. GetEvent (0x9116) until ObjectAdded / CaptureComplete
6. GetObjectHandles / GetObjectInfo for the new handle
7. GetObject (0x1009) - or EOS_GetObject (0x9104) if the debug log
   shows libgphoto2 using it for this camera - to download the JPEG
8. CloseSession (0x1003)

### Expected live-view sequence (TO-VERIFY)

1. OpenSession (0x1002)
2. SetRemoteMode (0x9114, param 1)
3. SetEventMode (0x9115, param 1)
4. Set device property `0xD1B0` (EOS_VF_Output) to PC output
   (property code seen in the vcam EOS reference; value TO-VERIFY).
   Emulator-derived, confirm from the --debug log before implementing.
5. InitiateViewfinder (0x9151)
6. Loop GetViewFinderData (0x9153) - each call returns one JPEG frame
7. TerminateViewfinder (0x9152) on stop

Note: the vcam EOS emulator rejects the first 14 GetViewFinderData
calls with `PTP_RC_CANON_NotReady` (0xA102) to simulate warm-up.
That is emulator behaviour, not a hardware fact. If the real 3000D
also returns NotReady at first, the Rust core must retry, not fail.
Record what the real camera does.

A public example of the same sequence on another EOS (M50) is:
OpenSession, SetRemoteMode 1, SetEventMode 1, SetProp EVFOutputDevice
= PC, GetViewFinderData, at about 25 fps. That is an M50 example,
not a 3000D measurement.

## Live View frame size and rate (TO-VERIFY)

- Frame format: JPEG, one frame per GetViewFinderData call. VERIFIED
  as the EOS live-view mechanism; size and rate are not verified
  for the 3000D.
- Analogous EOS models, for calibration only, do not use as fact:
  - EOS 1100D via `gphoto2 --capture-movie`: 1056 x 704 MJPEG at
    25 fps (gphoto support request #149).
  - EOS 600D live-view streaming write-up: 1056 x 704.
  - eos-movrec: 1024 x 680 for 40D / 50D, 848 x 560 for 450D,
    768 x 512 for 1000D.
  - So a plausible 3000D frame is 1056 x 704, but it is **not**
    asserted here. Measure it:
    ```bash
    gphoto2 --capture-preview --filename /tmp/preview-3000d.jpg
    file /tmp/preview-3000d.jpg
    gphoto2 --capture-movie --stdout | head -c 200000 > /tmp/movie.mjpeg
    ```
- Rate: measure by timing 20 `--capture-preview` calls, or by
  `--capture-movie` frame count over 10 seconds. Do not assume 25 fps
  or 30 fps. The Rust host in Task 6 must stream whatever rate the
  camera actually gives, not a hard-coded rate.
  Task 4 rule: do not default to 1056x704 until questions 4 and 7
  are answered.

## libgphoto2 support (VERIFIED from its own pages)

- libgphoto2 2.5.32 / 2.5.34 is the current release line on the
  supported-cameras page (checked 2026-11-29).
- PTP cameras "will already work out of the box, including special
  vendor features if we already implemented them"
  (gphoto.sourceforge.io/proj/libgphoto2/support.php).
- gphoto2 manpage: `--capture-image-and-download` "requires support
  in the driver and by the camera, currently newer Canon EOS and
  Nikon DSC are known to work."
- The 3000D is the same family as the 4000D / Rebel T100. libgphoto2
  2.5.20 added "Canon EOS M50, 4000D" IDs, and the gphoto-devel
  thread on the EOS 4000D concludes generic EOS support likely
  already works. That is evidence for trying gphoto2 first, not
  proof that capture / preview work on this exact body.

## Craft Anything check (VERIFIED via bridge, 2026-11-29)

- `craft-anything-cli 0.6.1`, doctor healthy, MCP self-test ok.
- `craft-anything-cli commands` returns a large tool list (hundreds
  of tools, output ~190 KB). The tools are oriented at files and
  binaries: open a target file / app / folder, disassembly, strings,
  pseudo-C, call graphs, evidence. No live USB / PTP capture tool
  was found in the list.
- Conclusion for Task 0: Craft Anything does **not** replace the
  gphoto2 / usbmon sniffing in Step 3. It is useful later, in Deep
  mode, for analysing binaries such as EDSDK.dll or libgphoto2
  itself, not for a live USB capture of the 3000D.
- Do not run a long `cargo install` / `cargo build` via the Oc Bridge:
  it was SIGKILLed after ~123 s on 2026-11-29. Long builds belong
  in the user's own terminal or in OpenCode on the laptop.

## Windows reference (digiCamControl, reference only)

- digiCamControl is Windows-only, uses Canon EDSDK over USB.
- Its webserver (port 5513) and MJPEG stream
  (`http://127.0.0.1:5514/live`) are already known to work for this
  camera in this project. That proves the camera does live view over
  USB, but it does not prove which PTP opcodes it uses - EDSDK
  hides them. Use digiCamControl only as a cross-check that a
  capture / live view works at all, not as the opcode source.

## Open questions (TO-VERIFY on hardware)

1. PID of the 3000D (`lsusb`).
2. Does `gphoto2 --auto-detect` name it "Canon EOS 3000D", or a
   generic / different name?
3. Does `--capture-image-and-download` work, and is the file
   5184 x 3456?
4. Does `--capture-preview` work, and what is the frame size?
5. Which download opcode does libgphoto2 use for this body:
   standard GetObject 0x1009 or EOS_GetObject 0x9104?
6. Does GetViewFinderData return NotReady at first, and how many
   retries are needed?
7. Live-view frame rate on this body, measured, not assumed.
8. Does the camera stay in PTP mode, or does it need a menu setting
   to enable PC connection? (If `gphoto2 --auto-detect` finds
   nothing, check the camera's communication / Wi-Fi settings:
   Wi-Fi on blocks USB on this body in earlier tests.)

## Sources

- gphoto2 manpage, Debian / Arch:
  https://manpages.debian.org/jessie/gphoto2/gphoto2.1.en.html
  https://man.archlinux.org/man/gphoto2.1.en.txt
- libgphoto2 supported cameras:
  https://gphoto.sourceforge.io/proj/libgphoto2/support.php
- libgphoto2 ptp2 USB transport (PTP container, bulk endpoints):
  https://raw.githubusercontent.com/gphoto/libgphoto2/master/camlibs/ptp2/usb.c
- PTP opcodes, libgphoto2 ptp.h:
  https://raw.githubusercontent.com/alexdu/piggyphoto/master/piggyphoto/ptp.h
- Wireshark PTP/IP dissector (standard + Canon EOS opcodes):
  https://www.wireshark.org/docs/wsar_html/packet-ptpip_8h_source.html
- PTP protocol reference (standard + Canon EOS opcodes, live view):
  https://deepwiki.com/petabyt/vcam/8.1-ptp-protocol-reference
- Canon EOS emulation, live view state machine:
  https://deepwiki.com/petabyt/vcam/6.1-canon-eos-emulation
- EOS 4000D support thread, gphoto-devel:
  https://sourceforge.net/p/gphoto/mailman/message/36435181/
- EOS 1100D capture-movie 1056x704, gphoto support request #149:
  https://sourceforge.net/p/gphoto/support-requests/149/
- USB IDs, Canon 04a9 (0x32d1 = EOS M100):
  https://devicehunt.com/view/type/usb/vendor/04A9/device/30FC
