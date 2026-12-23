# How the desktop works

## Programs

| Program | Job |
| --- | --- |
| `innos-desktop` | The compositor, built on Smithay. Owns every window. |
| `innos-desktop-ui` | Draws the desktop with GPUI: home screen, windows, dock, bar, welcome flow and installer. |
| `innos-diskd` | Root service that installs, updates and repairs the system. See [Installing](installer.md). |
| `innos-portal` | File pickers, the accent and [the app API](app-api.md) for Linux apps, over the session bus. |
| `innos-keyring` | Stores Linux apps' secrets (`org.freedesktop.secrets`) in innos. |

The compositor starts `innos-desktop-ui` twice on private connections: once for the dock and bar (`INNOS_DESKTOP_NATIVE`), once for the home screen and windows (`INNOS_DESKTOP_VIEW`). Only they can draw the desktop. If the UI crashes, it restarts in software rendering.

The compositor also starts `innos-portal` on a private connection and starts it again if it crashes.

## Windows

- The home screen sits below every window, and the dock and bar above. The compositor draws the wallpaper.
- The compositor owns position, stacking, focus, and minimized, maximized and snapped state. Drag to an edge or press Ctrl+Alt+arrows to snap.
- Linux apps are found from their `.desktop` files.
- Apps that allow it get a frame drawn by the compositor, with a header from the UI (route `?frame=<id>`). Others keep their own title bars.

## Screens

- Screens 2560 pixels or wider scale by 2. `INNOS_DESKTOP_SCALE` overrides it.
- Several screens go left to right. The first, usually the laptop panel, has the home screen, bar and dock; `INNOS_DESKTOP_PRIMARY=HDMI-A-1` picks another.
- Screens plugged in later aren't picked up yet.

## Backends

- On the ISO: DRM and libinput in a logind session. Ctrl+Alt+F1 to F12 switch terminals.
- Under X11 or Wayland, it opens as a window.
- Without a working driver, it draws in software on the firmware framebuffer.
