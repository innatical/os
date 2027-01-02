# The app API

Linux apps can use a few things that only innaticalOS has, like finding out whether HDR is on. This page is the guide to that API and the plan for the rest of it.

| Part | State |
| --- | --- |
| The accent color, light and dark | Works |
| `Display` | Works |
| `Confirm` | Works |
| `Activities` | Designed, but not built yet |
| Signing in with innaticalID | An idea for later |

Native apps use the [SDK](../../crates/innos-sdk/DESIGN.md) instead.

## Calling it

The API is a D-Bus service on the session bus, so any language with a D-Bus library can use it. The service is `com.innatical.os`, at `/com/innatical/os`. This asks whether any display has HDR on:

```sh
busctl --user get-property com.innatical.os /com/innatical/os com.innatical.os.Display Hdr
```

If the name isn't on the bus, the app is running somewhere else or on an older version. It should carry on without these features.

Where a freedesktop standard already covers something, innaticalOS implements that instead:

| Feature | Where it lives |
| --- | --- |
| Accent color, light and dark | `org.freedesktop.portal.Settings` |
| Opening and saving files | `org.freedesktop.portal.FileChooser`, which works today |
| Keeping the screen awake | Wayland idle inhibit, which works today |
| Whether HDR is on | `com.innatical.os.Display` |
| Checking that it's really the person | `com.innatical.os.Confirm` |
| Games, exports, installs and their progress | `com.innatical.os.Activities` |

The accent and the color scheme are `accent-color` and `color-scheme` in `org.freedesktop.appearance`. `innos-portal` answers those two, and the GTK backend answers the rest.

The interface files and docs are MIT, so apps that use them can have any license. Helper packages called `innsdk` may come later, starting with Rust and TypeScript. They'd only wrap the D-Bus calls.

## The interfaces

Each interface has a `Version` that goes up when something is added. A change that would break apps gets a new interface next to the old one, such as `com.innatical.os.Display2`.

```xml
<node>
  <interface name="com.innatical.os.Display">
    <property name="Version" type="u" access="read"/>
    <property name="Hdr" type="b" access="read"/>
  </interface>

  <interface name="com.innatical.os.Confirm">
    <property name="Version" type="u" access="read"/>
    <method name="Ask">
      <arg name="reason" type="s" direction="in"/>
      <arg name="confirmed" type="b" direction="out"/>
    </method>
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

### Confirm

An app can have the person give their password before it does something sensitive, like showing recovery codes:

```sh
busctl --user --timeout=300 call com.innatical.os /com/innatical/os com.innatical.os.Confirm Ask s "Show the recovery codes?"
```

The desktop draws the question and checks the password itself. **The app never gets the password,** only true if it was right, or false if the person cancelled.

- The call answers when the person does, so give it a long timeout. Most D-Bus libraries stop waiting after 25 seconds.
- The reason is shown in quotes under the app's name. It's cut at 120 characters and loses anything that isn't ordinary text.
- An app innaticalOS can't identify is shown as "An app".
- The question closes if the app leaves the bus or the screen locks.
- Only one question can be open at a time. After the person cancels one, every app has to wait a moment before asking again, and longer each time. Until then `Ask` fails with `LimitsExceeded`.

The answer only tells the app that the person is there. It doesn't give the app any new rights on the computer, and a program that isn't confined could skip asking.

### Activities

**This part isn't built yet.** An activity tells the desktop that an app is busy with something the person cares about, and the desktop decides what to do about it.

| Kind | What the desktop does |
| --- | --- |
| `game` | App updates wait until it ends |
| `export`, `install` | The app's dock icon shows the progress |
| `recording` | App updates wait until it ends |

- If an unknown kind is refused, the app should carry on without the activity.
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

- `innos-portal` finds the app ID from the caller's process, never from an argument.
- A Flatpak's ID only counts if it came from a system-wide install and a remote innaticalOS trusts, because anyone can build one with somebody else's ID.
- Control center shows the app's name when it knows the ID, and "Unknown app" otherwise.
- Flatpaks can't reach the service by default, so innos adds a global override that lets them talk to `com.innatical.os`.

### What this doesn't stop

A program that isn't confined, such as a script run in Terminal, can do anything the person can. It could start a Flatpak app with its own code inside and borrow its ID. That's true with or without this API, so protected features also need approval from the person.

## Signing in, later

An app could one day sign someone in with the innaticalID the desktop already uses. The rules would be:

- **Approved apps only.** The list ties an innaticalID client to a Flatpak app ID, and both innaticalID and the desktop enforce it.
- **Identifiable apps only.** A program that isn't confined could claim to be an app on the list, so being listed isn't enough.
- **The person confirms** the first time, in a prompt the desktop draws, and can take it back in Settings.
- **The token only works for the app's own client.** The app never gets the desktop's token.

Every other app signs in through the browser, as it does on any system.

## What's next

1. `Activities`, with the progress in the dock and the list in control center.
2. The published interface files and the first `innsdk` package.
