# Screen share: who picks what to share

The page asks for quality first (the web client's `ScreenShareDialog`). What happens next
depends on the shell, because each engine controls the "choose what to share" step
differently.

| Shell | Picker | How the share is captured |
| --- | --- | --- |
| **Windows (Tauri / WebView2)** | Strafe's own, with previews | Natively: `src-tauri/src/screen_capture.rs` |
| Windows, "Use Windows' picker instead" | WebView2's (Edge's) | `getDisplayMedia` (the only way to include sound) |
| **Linux on X11 (Electron)** | Strafe's own, with previews | `getDisplayMedia`, source chosen in `electron/src/media.js` |
| **Linux on Wayland (Electron)** | The desktop portal (KDE, GNOME) | `getDisplayMedia` through PipeWire |
| **macOS (Tauri / WKWebView)** | The system's | `getDisplayMedia` |

## Windows: the native path

WebView2 shows its own picker for every `getDisplayMedia` and has no API to choose the
source for it, so the Windows app captures the source itself:

1. `screen_capture_sources` lists monitors and top-level windows (visible, not minimised, not
   cloaked, not Strafe's own) with small previews, drawn with GDI (`PrintWindow` with
   `PW_RENDERFULLCONTENT` for windows) and sent as BMP data URLs.
2. `screen_capture_start` re-checks that the handle is still a monitor or window Windows
   lists, then captures it with Windows Graphics Capture (`windows-capture`), without the
   yellow border where Windows allows that.
3. Each frame (BGRA, even dimensions, averaged down by whole steps toward the chosen height,
   at most the chosen frame rate, never more than two in flight) is copied into one of three
   rotating WebView2 shared buffers and posted to the calling webview with
   `PostSharedBufferToScript` (`{"strafeScreenFrame":1,"w","h","seq"}`).
4. The page (`web/src/lib/voice/nativeScreenShare.ts`) turns each buffer into a `VideoFrame`,
   releases the buffer at once, and writes the frame to a `MediaStreamTrackGenerator`; the
   voice store publishes that track as the screen share. Call encryption applies to it like
   to any other track.
5. When the shared window closes, the shell emits `screen-capture-ended` and the page stops
   the share. Stopping from the page calls `screen_capture_stop`.

Anything that fails to start falls back to WebView2's picker, so a share never just fails.
There is no sound on the native path; Windows' own picker is still one click away for that.

## Linux on Wayland

Wayland lets no application see other windows or screens; only the portal may show them, so
a custom picker is not possible there. The app's dialog instead asks for "A screen" or "A
window" (the portal then lists only that kind) and offers "Same as last time": the last source
this run is handed back to Chromium, whose portal grant for it normally starts the share
without the portal asking again.

## macOS

WKWebView has no equivalent of WebView2's shared buffers or Chromium's track generators, so
the native path cannot reach a call there; the Mac app keeps the system's picker.
