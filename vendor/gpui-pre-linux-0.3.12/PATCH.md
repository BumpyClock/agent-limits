# Deferred initial presentation

Vendored from crates.io `gpui-pre-linux` 0.3.12. Cargo resolves this directory through the root `[patch.crates-io]` table. Other GPUI crates remain pinned to 0.3.12.

Only `src/linux/x11/window.rs` and `src/linux/wayland/window.rs` differ from the published implementation.

- X11 retains `show: false` as a deferred-map flag. The construction-time map hook does nothing. Explicit activation maps the window and then requests activation. ConfigureWindow requests issued during measurement precede MapWindow on the same connection.
- Wayland permits the initial bufferless configure handshake, but does not submit a scene until activation. A hidden resize records the desired first-present size. The initial configure replays that resize, and draw waits for matching dimensions before submitting a buffer. The resize helper operates on the shared state pointer, not a temporary owning window.
- `show: true` windows retain their ordinary mapping/presentation path. macOS and Windows do not use this crate.

The app retains its measured-height cache and requests activation from the first prepaint measurement. Actual provider data arriving afterward can still change the content height.

Verified with X11 map-event monitoring and native Wayland presentation tracing. Wayland focus and placement remain unverified. No sleeps participate in the lifecycle.
