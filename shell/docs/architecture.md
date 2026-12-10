# How the shell works

## Programs

| Program | Repo | Job |
| --- | --- | --- |
| `innos-shell` | this one | The compositor, built on Smithay. Owns every window. |
| `innos-shell-ui` | frontend (closed) | Draws the desktop natively with GPUI: home screen, app windows like Files and Settings, dock, top bar, welcome flow and installer. |
| `innos-shell-view` | this one | The same desktop in WPE WebKit. For development against a separate innos, and for sign-in flows on the image. |
| `innos-installer` | this one | Root service behind the install flow. See [Installing](installer.md). |
| `innos-portal` | this one | File pickers for Linux apps. |

The compositor starts `innos-shell-ui` (`INNOS_SHELL_NATIVE`) and the view program (`INNOS_SHELL_VIEW`) on private Wayland connections, so they're the only clients that can be the shell. If `innos-shell-ui` crashes, it draws in software (Mesa's lavapipe) for the rest of that login. Without it there's no dock or bar.

## Views and layers

- **Home screen:** full screen, beneath every window.
- **Window views:** one per desktop app window.
- **Layers:** the dock and top bar, full screen above every window. Each takes clicks only where it says it can.

The compositor draws the wallpaper, so the home screen doesn't repaint it when windows move.

## Windows

- The compositor owns position, stacking, focus, and minimized, maximized and snapped state.
- Dragging a window to an edge snaps it. Ctrl+Alt+arrows snap the focused one.
- **Linux apps** are found from their `.desktop` files and icon themes, launched by the compositor, and matched back to their windows.
- **Frames:** apps that accept server-side decorations get a frame. The compositor draws the panel, border, shadow and rounded corners, and clips the app to them. On top, the compositor has the UI open a small header window (route `?frame=<id>`) that draws the desktop's collapsed header, so its controls and menus are the real ones.
- Apps that insist on their own decorations get no frame and move and resize with their own title bars.

## Screens and scaling

- It scales by 2 on screens 2560 pixels wide or more. `INNOS_SHELL_SCALE` overrides it.
- With several screens it drives all of them, left to right. The first is the main screen, with the home screen, bar and dock. A laptop panel goes first; `INNOS_SHELL_PRIMARY=HDMI-A-1` picks another.
- Other screens show the wallpaper and windows. Windows open on the screen with the pointer and move when dragged across.
- Screens plugged in after it starts aren't picked up yet.

## Backends

- **On the ISO:** DRM and libinput in a logind seat session, drawing its own pointer. Ctrl+Alt+F1 to F12 switch virtual terminals. Explicit sync (`linux-drm-syncobj-v1`) is on when the driver supports it.
- **Under X11 or another Wayland compositor**, as in the dev container, it opens as a window.
- If no driver can drive the card, it falls back to the firmware's framebuffer and draws in software.
