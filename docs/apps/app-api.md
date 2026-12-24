# The app API

Ordinary Linux apps can use a few things that only innaticalOS has, like finding out whether HDR is on. This page is both the guide to that API and the plan for the rest of it.

| Part | State |
| --- | --- |
| The accent color, light and dark | Works |
| `Display` | Works |
| `Activities` | Designed, but not built yet |
| Signing in with innaticalID | An idea for later |

Native apps use the [SDK](../../crates/innos-sdk/DESIGN.md) instead, and get the same features there where they make sense.

## Calling it

The API is a D-Bus service on the session bus, so an app in any language can use it with the D-Bus library it already has. The service is `com.innatical.os`, at `/com/innatical/os`. For example, this asks whether any display has HDR on:

```sh
busctl --user get-property com.innatical.os /com/innatical/os com.innatical.os.Display Hdr
```

If the name isn't on the bus, the app is running somewhere else or on a version that's too old. It should carry on without these features.

You don't need the API for everything. When a freedesktop standard already covers something, innaticalOS implements the standard, and apps that follow it work without knowing about us.

| Feature | Where it lives |
| --- | --- |
| Accent color, light and dark | `org.freedesktop.portal.Settings` |
| Opening and saving files | `org.freedesktop.portal.FileChooser`, which works today |
| Keeping the screen awake | Wayland idle inhibit, which works today |
| Whether HDR is on | `com.innatical.os.Display` |
| Games, exports, installs and their progress | `com.innatical.os.Activities` |

The accent and the color scheme are `accent-color` and `color-scheme` in `org.freedesktop.appearance`. `innos-portal` answers those two, and the GTK backend answers the rest.

The interface files and docs are MIT, so apps that use them can have any license. Helper packages called `innsdk` may come later, starting with Rust and TypeScript. They'd only wrap the D-Bus calls and wouldn't get any extra access.

## The interfaces

Each interface has a `Version` that goes up when something is added. A change that would break apps gets a new interface next to the old one, such as `com.innatical.os.Display2`.

```xml
<node>
  <interface name="com.innatical.os.Display">
    <property name="Version" type="u" access="read"/>
    <property name="Hdr" type="b" access="read"/>
  </interface>

  <interface name="com.innatical.os.Activities">
    <property name="Version" type="u" access="read"/>
    <method name="Begin">
      <arg name="kind" type="s" direction="in"/>
      <arg name="title" type="s" direction="in"/>
      <arg name="options" type="a{sv}" direction="in"/>
      <arg name="activity" type="o" direction="out"/>
    </method>
  </interface>

  <interface name="com.innatical.os.Activity">
    <method name="SetProgress">
      <arg name="fraction" type="d" direction="in"/>
    </method>
    <method name="End"/>
    <signal name="Ended"/>
  </interface>
</node>
```

`Hdr` is true while any display has HDR on, and `PropertiesChanged` says when that changes.

### Activities

This part isn't built yet.

An activity tells the desktop that an app is busy with something the person cares about. The app says what it's doing, and the desktop decides what to do about it.

| Kind | What the desktop does |
| --- | --- |
| `game` | App updates wait until it ends. |
| `export`, `install` | The app's dock icon shows the progress. |
| `recording` | App updates wait until it ends. |

- An app that gets an unknown kind refused should carry on without the activity.
- An activity ends when the app calls `End` or leaves the bus, so a crash never leaves one behind.
- A launcher can pass a pidfd as the `process` option. The activity then lasts until that process exits, even if the launcher closes first.
- Control center lists every activity, and the person can end any of them. The app then gets `Ended`.
- An app can hold 8 activities at once, and titles are cut at 128 characters.

Holding back notifications during a game belongs here too. Raising performance can be added to `game` later without changing the interface.

## Who is calling

Any program can claim a name, so the API never trusts one. What an app can use depends on what innaticalOS can check about it.

| App | What innaticalOS knows | What it can use |
| --- | --- | --- |
| Native app | Exactly which app it is, because innos runs it | What its manifest was granted |
| Flatpak app | Its app ID, read from the sandbox, and which remote it was installed from | Open features, and protected ones it's approved for |
| [Confined app](../development/permissions.md), such as an AppImage | The ID `innos-confine` gave it, which it can't change | Open features |
| Anything else, such as a script | Only which person is running it | Open features |

Everything in version 1 is open. An open feature gives away nothing private, and the worst a program can do with it is a nuisance the person can see and stop.

`innos-portal` finds the app ID from the caller's process, the way the desktop portal does, and never from an argument. Control center shows the app's name when it knows the ID and "Unknown app" otherwise. An app ID only counts if the app came from a system-wide install and a remote innaticalOS trusts, because anyone can build a Flatpak with somebody else's ID.

Flatpak apps can't reach the service by default, so innos adds a global override when it starts that lets them talk to `com.innatical.os`.

### What this doesn't stop

A program that isn't confined, such as a script run in Terminal, can do anything the person can. It can read other apps' files, and it can start a Flatpak app with its own code inside and borrow its ID. That's true with or without this API, so protected features also need approval from the person.

## Signing in, later

An app could one day sign someone in with the innaticalID the desktop already uses. These are the rules it would have to follow:

- Only apps innatical has approved can use it. The list ties an innaticalID client to a Flatpak app ID, and innaticalID enforces it as well as the desktop.
- The app must be one innaticalOS can identify. Being on the list isn't enough, because a program that isn't confined could claim to be an app that is.
- The person confirms the first time, in a prompt the desktop draws, and can take it back in Settings.
- The app gets a token that only works for its own client, and never the desktop's own token.

Every other app signs in through the browser, as it does on any system.

## What's next

`Activities` comes first, with the progress in the dock and the list in control center. After that come the published interface files and the first `innsdk` package.
