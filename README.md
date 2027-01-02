<img src="assets/logo/kit/forma-symbol-app-icon.svg" alt="Forma logo" width="72" />

# Forma

[![Release](https://img.shields.io/github/actions/workflow/status/aiyu-ayaan/Forma/release.yml?branch=master&label=release&logo=githubactions&logoColor=white)](https://github.com/aiyu-ayaan/Forma/actions/workflows/release.yml)
[![Latest release](https://img.shields.io/github/v/release/aiyu-ayaan/Forma?include_prereleases&label=version&logo=github)](https://github.com/aiyu-ayaan/Forma/releases)
[![License: Apache-2.0](https://img.shields.io/github/license/aiyu-ayaan/Forma)](LICENSE)
[![Last commit](https://img.shields.io/github/last-commit/aiyu-ayaan/Forma/master)](https://github.com/aiyu-ayaan/Forma/commits/master)
[![Open issues](https://img.shields.io/github/issues/aiyu-ayaan/Forma)](https://github.com/aiyu-ayaan/Forma/issues)

![Rust](https://img.shields.io/badge/built%20with-Rust-000000?logo=rust&logoColor=white)
![egui](https://img.shields.io/badge/interface-egui-5BE7A9)
![Android](https://img.shields.io/badge/runs-Android%20images-3DDC84?logo=android&logoColor=white)
![MCP](https://img.shields.io/badge/AI%20agents-MCP%20server-1A1A1A)
![Platforms](https://img.shields.io/badge/platforms-Linux%20%7C%20Windows-informational)

A desktop app that downloads Android system images, runs them and shows each device in its own compact
window, like the Android Emulator. One command, `forma`, starts your default device, and an MCP server lets
AI agents use devices too.

Forma is a window and device manager around Google's Android Emulator engine. It downloads the engine and the
images directly from Google and never redistributes them.

- **Android versions** straight from Google, with the recommended one marked; downloads show progress, pause, resume and are checked, after you accept Google's licence
- **Compact device window** without a title bar: touch, keyboard and a slim toolbar with close, minimize, power, volume, rotate, screenshot, record, layout, back, home, recent apps and more
- **Four shapes from one device**: switch a running device between Phone, Foldable, Tablet and Desktop
- **Extended controls**: calls, text messages, signal and network speed, battery, fingerprint, sensors, tilt, location, snapshots and the clipboard
- **Screenshots and recordings** with sound, from the toolbar or the command line
- **Quick boot**: a device continues where it stopped; a cold boot is one click or option away
- **Command line** that takes the options of Google's `emulator`
- **Headless** devices for scripts and AI agents, silent by default
- **MCP server** on this computer only; deleting a device always needs your click in Forma
- **Finds what you have**: adds images and devices from a folder without copying them
- **One engine per device**, so a second start never damages the data
- **Files and apps**: install an APK, copy files to and from a device, by button or by dropping them on the window
- **Log view** with a filter, and **port forwarding** in both directions
- **Devices as code**: `forma.toml` declares a device with its apps, permissions, files and settings, and `forma up` makes it so
- **Throwaway copies**: start a device many times from one saved state, within seconds, without changing it
- **Updates inside the app**: Forma offers a newer version with its release notes and installs it after your click
- **Sleep when not used**: a device nobody uses saves its state and frees its memory, and continues at the next click
- **Google's Android CLI** as an optional download for AI agents, with updates through Forma
- **Several devices at once**, for example to test an app on different versions of Android
- **Move or wipe a device**, and a **Storage page** that shows what takes space and cleans up
- **Drive check** before a start: a missing drive or a full one gives a clear message

**Status:** tested on Linux with an x86-64 processor and KVM. On Windows the installer and the command line work, but
no device has been started on a real Windows computer yet. In the Extended controls, location, fingerprint and
loading a snapshot are not tested yet.

## How it fits together

```mermaid
flowchart LR
    subgraph You
        Term["Terminal<br/>forma"]
        List["Device list<br/>versions, devices, settings"]
        Agent["AI client"]
    end

    subgraph Forma["Forma: Rust, one program"]
        Win["Device window<br/>one process per device"]
        Head["Headless start"]
        Mcp["MCP server<br/>standard input and output"]
        Store["Store<br/>images, devices, settings"]
        Down["Downloads<br/>resume and checksum"]
    end

    Engine["Google's emulator engine<br/>one per device"]
    Google(("Google<br/>images and engine"))
    Disk[("Your folders<br/>images and device data")]

    Term --> Win & Head
    List --> Win
    List --> Down
    Agent --> Mcp
    Mcp --> Win & Head & Down
    Win & Head --> Engine
    Win <-->|"gRPC on 127.0.0.1: picture, touch, keys"| Engine
    Win -->|"adb: layouts, APK files, controls"| Engine
    Down -->|HTTPS| Google
    Down --> Store
    Store --> Disk
    Engine --> Disk
```

Each device window is its own process, and the engine runs apart from it. So a window can close while the device
keeps running, and the device list can close without stopping anything.

## Screenshots

**Device window**

<p align="center"><img src="assets/screenshots/device.png" alt="An Android phone in the Forma window with the toolbar beside it" width="320" /></p>

**Extended controls**

<p align="center"><img src="assets/screenshots/extended-controls.png" alt="Extended controls with sliders for the sensors and the turn of the device" width="75%" /></p>

**Android versions and settings**

<p>
  <img src="assets/screenshots/versions.png" alt="List of Android versions with the recommended one on top" width="49%" />
  <img src="assets/screenshots/settings.png" alt="Settings for storage, quick boot, sound and AI clients" width="49%" />
</p>

## Download

Get the newest files from the [releases page](https://github.com/aiyu-ayaan/Forma/releases/latest):

| System | File |
| --- | --- |
| Linux, any distribution with glibc 2.35 or later (Ubuntu 22.04, Debian 12, Fedora 36) | `Forma-<version>.AppImage` |
| Ubuntu 22.04, Debian 12, or later | `forma_<version>_amd64.deb` |
| Windows, 64 bit | `Forma-<version>-setup.exe` |

What changed is in the [changelog](CHANGELOG.md).

### Requirements

- An x86-64 processor with hardware virtualisation turned on: KVM on Linux, the feature "Windows Hypervisor Platform" on Windows
- About 5 GB of free memory for each running device with a current Android
- Several gigabytes on the drive for each Android version and each device

### Linux, with one command

```sh
curl -fsSL https://raw.githubusercontent.com/aiyu-ayaan/Forma/master/scripts/install-linux.sh | sh
# ... | sh -s -- --channel beta     beta builds too (or alpha)
# ... | sh -s -- --version 1.0.0    a specific release
# ... | sh -s -- --uninstall        remove it; devices, images and settings are kept
```

It needs no administrator rights. The [script](scripts/install-linux.sh) puts the AppImage into `~/.local/share/forma-app`, adds the menu entry with the logo and links the command `forma` into `~/.local/bin`. Google's engine also needs some common libraries, such as PulseAudio's and NSS, that a desktop normally has. With the Debian package `apt` takes care of them.

### Debian package

```sh
sudo apt install ./forma_*_amd64.deb
```

`apt` installs every library that Forma and Google's engine need, and `adb`. `forma -accel-check` tells whether KVM is ready. If access is missing, run `sudo usermod -aG kvm $USER` and log in again.

### Windows

Run the installer. It installs Forma for the current user without administrator rights, adds it to the Start menu and puts `forma` on the `PATH`. Images and devices stay when you remove Forma. If `adb` is missing, Forma downloads it from Google together with the first Android version.

The installer is not signed, so Windows may show a warning at the first start. Starting a device is not tested on a real Windows computer yet; please [report](https://github.com/aiyu-ayaan/Forma/issues) what you find.

### Updates

Forma asks GitHub for a newer version when its window opens and shows what is new. Nothing installs before you click **Update**. The page **About** checks at any time and turns the check at the start off, and `forma update` does the same in a terminal.

| Installed as | What Update does |
| --- | --- |
| AppImage | Replaces its own file and opens again. Devices that run stay on |
| Debian package | Downloads the new package and installs it with `apt`; your system asks for the password |
| Windows installer | Downloads the new installer and starts it. Stop your devices first |

Forma compares every download with the SHA-256 checksum that GitHub lists for it. Images, devices and settings stay. A Forma that you built yourself does not update itself.

## Build and run

You need a current stable Rust and, for layouts, APK files and logs, `adb` on the `PATH`.

```sh
./run.sh                             # dev flavour: start your default device
./run.sh prod                        # the same with the optimised prod flavour
./run.sh app                         # open the window with devices, downloads and settings
./run.sh prod list                   # any other command of forma
```

The first start opens the device list. Choose the folders for images and devices under Settings before the first download. An image with Google Play needs several gigabytes.

On Linux the first time the device list opens, Forma adds itself to the app menu and links the `forma` command into `~/.local/bin`, unless a `forma` command exists already. If your shell does not find it, add that folder to your `PATH`.

### Build the packages

The files land in `target/packages`.

```sh
packaging/build-linux.sh prod        # the Debian package and the AppImage; without a name also the dev flavour
packaging/build-windows.sh           # the installer for Windows
```

The first runs on Linux and needs Docker. The second runs on Windows in Git Bash and needs Rust with Microsoft's build tools and [NSIS](https://nsis.sourceforge.io).

There are two flavours. They install side by side and use the same images, devices, saved states and folders. Quick boot, sound and the default device are settings of each flavour, so a change in one does not touch the other. A device runs in one of them at a time.

| Flavour | Package | Command |
| --- | --- | --- |
| prod | `forma` | `forma` |
| dev | `forma-dev` | `forma-dev` |

## Command line

```sh
forma                    # start your default device
forma start NAME         # start another device
forma start --headless   # start it without a window, for scripts and AI agents
forma list               # show your devices
forma stop               # save and stop the running device; add its name if several run
forma screenshot         # save a picture of the screen in your Pictures folder
forma record             # record a video with sound until Ctrl+C, in your Videos folder
forma scan FOLDER        # add images and devices that are already in a folder
forma up                 # create and set up the device of forma.toml
forma app                # open the window with devices, downloads and settings
forma --help
```

`forma` starts the device marked **Default** in the device list, or the first one while none is marked. Set the environment variable `FORMA_DEVICE` to a name to start that one instead, for example `export FORMA_DEVICE=android-17` in your shell profile. Without any device it opens the list, so you can create one.

The command runs as long as the device and prints the engine's messages. Ctrl+C saves the state and stops the device, which takes a few seconds; the command returns after that. A second Ctrl+C returns at once and lets the engine finish alone.

| Option | Effect |
| --- | --- |
| `--window` | Shows the device in a window. This is the default, and it also opens a window for a device that runs headless |
| `--headless`, `-no-window` | No window |
| `-no-snapshot` | Boots fresh, saves nothing and removes the old saved state. Apps and files stay |
| `-no-snapshot-load` | Boots fresh, but saves the state at the end |
| `-no-snapshot-save` | Drops everything that changes in this run |
| `-wipe-data` | Deletes all apps and files of the device first. Asks before |

The commands of Google's `emulator` work too: `forma -avd NAME`, `forma @NAME` and `forma -list-avds`. Forma passes every other [option of Google's emulator](https://developer.android.com/studio/run/emulator-commandline) to the engine, for example `-memory 4096`, `-cores 4`, `-gpu host`, `-port 5556` or `-verbose`. It refuses the real webcam.

## Quick boot and cold boot

A device starts with a quick boot: it continues from the state saved at the last stop. `forma start NAME --cold-boot`, or Cold boot in the device list, boots Android fresh once. Settings turns quick boot off for good, and `--quick-boot` overrides that for one start. Each device runs only once at a time; a second start is refused, also from the other flavour.

## Sleep when not used

Off at first. In Settings under **Sleep when not used** choose 5, 15 or 30 minutes. A device that nobody uses then saves its state and stops, which frees its memory, processor and graphics. Its window stays, usually black, because Android turns its screen off by then. A click or a key continues where you were, and so does any MCP tool.

Use means a click or a key in the window, an MCP tool, or work inside Android, so a test over adb or a video keeps the device awake. A sleeping device is gone for adb until it wakes. A throwaway copy only pauses, because it has no state to save: that frees the processor, not the memory.

These stay awake: a device that records, one that runs without saving its state, and one from `forma start --headless`, because that command ends with its device.

## Close, minimize, keep running

- **Close** in the toolbar saves and stops the device, like in the Android Emulator.
- **More > Close window, keep running** leaves the device on. Open it again from the device list or with `forma start NAME`.
- The device list opens from the app menu, with **More > Devices and settings** on a device, or with `forma app`. Closing it stops nothing.
- Drag the frame of a device window to move it, and its edges to resize it.

## Extended controls

**More > Extended controls** on a device opens a window that simulates what a computer lacks:

| Page | What you can do |
| --- | --- |
| Phone | Call the device, hang up, answer, hold or refuse a call, send a text message |
| Cellular | Signal strength, network speed, calls and mobile data on, roaming or off |
| Battery | Level and charger |
| Fingerprint | Touch the sensor with one of ten fingers |
| Sensors | Temperature, light, air pressure, humidity, proximity, magnetic field and the turn of the device |
| Location | Set a place. The device never learns where you are |
| Snapshots | Save the device at this moment, load it again later, delete it |
| Clipboard | Send text to the device or get it from there. Nothing is shared by itself |
| Files and apps | Install an APK, send a file to the Download folder, look through the folders and save a file on this computer |
| Ports | Let this computer reach a server on the device, or the device a server on this computer. Ports stay open until the device stops |
| Log | What Android and the apps write, live. Filter by text and level, pause, copy |

**More > Files and apps** and **More > Log** open these pages directly.

Devices made by an earlier version get a modem and GPS at their next start, which is a full boot once.

## Several devices, one device list

Different devices can run at the same time. Each one uses about 4 GB of memory. The same device never runs twice. The window with devices, downloads and settings exists once for each flavour: opening Forma again brings it to the front.

## Throwaway copies

Copies are off at first. Turn them on in Settings under **Throwaway copies**, and choose how many may run at once, for all devices together. The first choice is 2. Each copy takes about 5 GB of memory. The limit counts for the command line and for AI agents too, and no MCP tool can change it. On a computer without a desktop set `"copies": true` and `"max_copies"` in `~/.config/forma/settings.json`.

Boot a device once, set it up and stop it. Then start copies of it:

```sh
forma start phone --copy                 # begins at the saved state of phone
forma start phone --copy --headless      # a second one, for a script or an AI agent
forma start phone --copy --from clean    # begins at the snapshot "clean"
```

A copy is called after its device and its port, for example `phone~5556`. That name works in every other command, such as `forma stop phone~5556`. Everything a copy changes is gone when it stops, and the device stays as it was. While copies run, the device itself cannot start, move or be wiped. Copies of one device that run together must begin at the same point. A copy cannot record videos. Its changes are in the folder for temporary files, which on many systems is in memory.

Use few copies and use them again:

```sh
forma reset phone~5556        # back to where the copy began, for the next test; its window closes
forma pause phone~5556        # no processor time while it waits; the next command continues it
forma resume phone~5556       # continue it, for example before you use adb yourself
```

Forma refuses a copy that does not fit into the free memory.

AI agents get a copy with `copy` in `start_device`, and use it again with `reset_copy` and `pause_copy`.

## Devices as code: forma.toml

A file in your project says what the device has. Forma creates the device and brings it to that state, as Bicep or Terraform do for servers. Everyone in a team, the CI and an AI agent get the same device.

```toml
[device]
name = "my-app"
android = "37.2"
layout = "phone"
reverse_ports = [8080]        # localhost:8080 on the device is port 8080 of this computer

[[app]]
apk = "app/build/outputs/apk/debug/app-debug.apk"
package = "com.example.app"
permissions = ["CAMERA", "POST_NOTIFICATIONS"]
locale = "de-DE"

[[file]]
from = "testdata/photo.jpg"
to = "/sdcard/Download/photo.jpg"

[settings.global]
window_animation_scale = 0
```

```sh
forma init                    # write a first forma.toml with every field explained
forma plan                    # show what would change: + add, ~ change, - remove
forma up                      # create, start and set up the device, then return
forma up --copies 3 --headless   # three throwaway copies with everything installed
forma down                    # stop the device and its copies
```

- `forma up` applies only what changed, for example a new build of the APK. A second run changes nothing. It also repairs what somebody removed by hand.
- What you delete from the file is removed from the device, but only if `forma up` had put it there.
- It never takes over a device that you created yourself, and it never deletes a device. For another Android version choose another name.
- `--copies` prepares the device once and saves the snapshot `forma-up`. Later runs start copies from it directly. The device itself must be stopped.
- A missing Android version is downloaded. On a computer without a desktop add `--accept-licence` to accept Google's licence.
- `locale` is the language of that one app and needs Android 13. Images with the Play Store do not let anyone change the language of the whole system.

## Move, wipe and delete a device

On the page Devices, **More** has three entries for a stopped device:

- **Move to another folder** moves its data, also to another drive. The old data goes only after the copy is complete.
- **Wipe** removes all apps, files and snapshots. The device starts like new.
- **Delete** removes the device itself.

## See and free storage

The page **Storage** shows the size of the engine, each Android version, each device and unfinished downloads. For a device it lists apps and files, the saved state, your snapshots and the cache. **Clean up** removes what you tick:

| Choice | What you lose |
| --- | --- |
| Unfinished downloads | Paused downloads start from zero |
| Saved states and caches of stopped devices | The next start is a cold boot. Apps, files and your snapshots stay |
| Android versions without a device | A new device needs the download again |

The saved state is often the largest part, several GB for each device. It comes back at the next stop unless you choose Cold boot in Settings.

## Take screenshots and record

Screenshots and recordings take `-o FILE` and, if several devices run, the name of the device. `forma record --time-limit 10` finishes by itself. Both commands print the path of the file. The toolbar of the device window has a button for each. Videos are WebM and at most 4 hours long, a limit of Google's engine.

## Sound

A device with a window plays its sound on this computer, a headless one is silent. Settings changes this to always or never, from the next start of a device. A headless device that gets a window later stays silent until it is started again. Recordings have sound in every case.

## Use the files you already have

Forma finds devices in its own folder at every start. `forma scan FOLDER`, or Scan under Settings, also adds the engine and images of an Android SDK, and everything from an older Forma folder, for example after a new installation of the system. It links to the files and copies nothing. Devices of Android Studio are skipped, because they lack the layouts.

## Control it over MCP

`forma mcp` is an MCP server over standard input and output. It opens no network port. Example for an MCP client:

```json
{
  "mcpServers": {
    "forma": { "command": "forma", "args": ["mcp"] }
  }
}
```

If the client does not find `forma`, use the full path that Settings shows.

While **Throwaway copies** are off in Settings, AI agents use one device at a time. `start_device` then gives an agent the device that already runs, no matter who started it or which one the agent asked for, and several projects share it. Turn copies on if agents may run several devices at once.

`start_device` tells an agent how it can run a device:

| Parameter | Values |
| --- | --- |
| `mode` | Left out: with a window if there is a desktop, and a device that already runs stays as it is. `window` also opens a window for a headless device, `headless` starts without one |
| `copy` | `true` starts a throwaway copy; `snapshot` chooses where it begins |
| `fresh_boot` | `true` boots Android from the beginning instead of the saved state |
| `save_state` | `false` saves nothing when the device stops |
| `layout` | `phone`, `foldable`, `tablet` or `desktop` |
| `wait_for_boot` | `true` returns only when Android is ready for apps |

An agent works with an app by its elements, so it needs no picture and no coordinates:

| Tool | What it does |
| --- | --- |
| `read_screen` | Lists the elements on the screen with text, id, description and state |
| `tap_element` | Waits for an element by text, id or description and taps it |
| `wait_for_element` | Waits until an element appears, or until it is gone |
| `read_crashes` | Stack traces of crashes and of apps that did not answer |
| `snapshot` | Saves the whole device under a name, and goes back to it |
| `set_network` | Offline or online, speed and signal |
| `set_location` | Tells the device where it is |

An agent can also declare the whole device, see [Devices as code](#devices-as-code-formatoml):

| Tool | What it does |
| --- | --- |
| `environment_format` | Explains `forma.toml` with an example |
| `plan_environment` | Shows what would change, from a file or from text |
| `apply_environment` | Makes it so. With `copies` it returns throwaway copies with everything installed, one for each test or agent |

The other tools list and download images, create, list and stop devices, change the layout, install an APK, take a screenshot, tap, swipe, type and read logs.

## Google's Android CLI for AI agents

Optional. On the page **Android versions** under **Optional, for AI agents**, or with `forma android-setup`, Forma downloads [Google's Android CLI](https://developer.android.com/tools/agents/android-cli). It adds what Forma does not have: the official Android docs, Compose previews without a device, a profiler, APK analysis, Crashlytics data, and creating and building projects.

```sh
forma android-setup                         # download it, later: update it
forma android docs search "app widgets"
forma android layout --device=emulator-5554
forma android --help
```

AI agents use it through the MCP tool `android_cli`. Signing in to Google (`forma android auth login`) and adding skills stay with you.

- **Licence:** the CLI belongs to the Android SDK, and its [terms](https://developer.android.com/studio/terms) do not allow others to pass it on. Forma contains no part of it. It downloads the CLI from Google to your computer after you accept the terms. [Google's skills](https://github.com/android/skills) are under the Apache License 2.0.
- **Where it is:** in the images folder of Forma, about 440 MB. Another Android CLI on your computer stays as it is.
- **Updates:** only through Forma, with **Update** on that card or `forma android-setup`. Forma refuses the commands `sdk`, `emulator` and `update` of the CLI, because they would change its engine, images and devices behind its back.
- **Checks:** Forma compares Google's package with the checksum in Google's list. That package holds a launcher, which then gets the main program from Google itself.
- **Usage data:** Forma turns off the metrics of the CLI (`--no-metrics`).
- **Skills** are instructions for AI agents. **Add the basic one** and **Add all** write them into the folders of the agents you use, such as `~/.claude/skills`. **Update** overwrites changes you made to them.

## Tests

```sh
cargo test
python3 scripts/acknowledgements.py --check   # the list of licences fits the dependencies
```

## Make a release

A commit on `master` whose subject starts with a marker opens a release pull request with the new version and the changelog. Merging that pull request runs the tests, builds the packages, installs each one on a fresh machine and publishes the release. Never change the version by hand.

```sh
git commit --allow-empty -m "!feat : What this release brings"
git push            # opens the release pull request; merge it to release
```

| Marker | From | To |
| --- | --- | --- |
| `!fix` | `1.4.2` | `1.4.3` |
| `!feat` | `1.4.2` | `1.5.0` |
| `!major` | `1.4.2` | `2.0.0` |
| `!alpha`, `!beta` | `1.4.2` | `1.4.3-alpha.1`, `1.4.3-beta.1` |
| `!stable` | `1.4.3-beta.2` | `1.4.3` |
| `!patch` | `1.4.2` | `1.4.2`, built again without a pull request |

`!fix(linux)` or `!fix(windows)` builds for one system only. If a release fails, nothing is published: run the workflow **Release** by hand with the mode `release` to try again.

## Licence

Forma is released under the [Apache License 2.0](LICENSE). You may use, change and share it, also commercially, as long as you keep the licence and its notices.

**Open source inside Forma.** The program contains about 300 open source works, mostly under the MIT License and the Apache License 2.0. **About > Acknowledgements** lists each one with its licence, its source and the full text; the same list is in [`assets/acknowledgements.json`](assets/acknowledgements.json). After a change of the dependencies `python3 scripts/acknowledgements.py` writes it again.

| Built with | Licence |
| --- | --- |
| [egui and eframe](https://github.com/emilk/egui), the interface | MIT or Apache-2.0 |
| [wgpu](https://github.com/gfx-rs/wgpu), the graphics | MIT or Apache-2.0 |
| [tokio](https://github.com/tokio-rs/tokio), [tonic](https://github.com/hyperium/tonic) and [prost](https://github.com/tokio-rs/prost), the connection to the engine | MIT, Apache-2.0 |
| [rmcp](https://github.com/modelcontextprotocol/rust-sdk), the MCP server | Apache-2.0 |
| [ureq](https://github.com/algesten/ureq) and [rustls](https://github.com/rustls/rustls), the downloads | MIT or Apache-2.0 |
| [AppImage runtime](https://github.com/AppImage/type2-runtime) with libfuse, in the AppImage | MIT, LGPL-2.1 |

**Not part of Forma.** Google's emulator engine, the Android images, the platform tools and the Android CLI are Google's work under Google's own [terms](https://developer.android.com/studio/terms). Forma never passes them on. It downloads them from Google to your computer after you accept those terms.

Android is a trademark of Google LLC. Forma is not affiliated with Google.

## Developer

Designed and built by [aiyu-ayaan](https://github.com/aiyu-ayaan) · [aiyu.co.in](https://aiyu.co.in)
