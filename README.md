<img src="assets/logo/forma-horizontal.svg" alt="Forma" width="320">

A desktop app that downloads Android system images, runs them and shows each device in its own compact window, like the Android Emulator. Written in Rust for Linux and Windows.

Forma is a window and device manager around Google's Android Emulator engine. It downloads the engine and the images directly from Google and never redistributes them.

Status: early development. The first version runs on Linux with an x86-64 processor and KVM. Windows is planned and not tested yet.

## What works

- Lists Google's Android versions and marks the recommended one
- Downloads the engine and an image with progress, pause, resume and a checksum check, after you accept Google's licence
- Shows each device in its own window without a title bar, with touch, keyboard and a slim toolbar: close, minimize, power, volume, rotate, screenshot, record, layout, back, home, recent apps and more
- **More > Extended controls** simulates calls, text messages, signal and network speed, battery, fingerprint, sensors, tilt, location, snapshots and the clipboard. Devices made by an earlier version get a modem and GPS at their next start, which is a full boot once
- Starts, lists and stops devices from the command line, with the options of Google's `emulator`
- Runs devices headless, for scripts and AI agents
- Saves the state of a device when it stops, so the next start continues there; Settings can turn this off
- Switches a running device between Phone, Foldable, Tablet and Desktop
- Installs an APK that you drop on the device window
- Lets an AI client do the same over MCP; deleting a device always needs your click in Forma

## Install on Ubuntu or Debian

Build the package (needs Docker) and install it. `apt` installs every library that Forma and Google's engine need, and `adb`.

```sh
packaging/build-deb.sh prod
sudo apt install ./target/packages/forma_*_amd64.deb
```

The package runs on Ubuntu 24.04 and later. The processor needs KVM: `forma -accel-check` tells whether it is ready. If access is missing, run `sudo usermod -aG kvm $USER` and log in again.

There are two flavours. They install side by side and use the same settings, images, devices and saved states. A device runs in one of them at a time.

| Flavour | Package | Command |
| --- | --- | --- |
| prod | `forma` | `forma` |
| dev | `forma-dev` | `forma-dev` |

`packaging/build-deb.sh` without a name builds both.

## Build and run

You need a current stable Rust and, for layouts, APK files and logs, `adb` on the `PATH`.

```sh
cargo run --release                  # prod flavour
cargo run --features dev             # dev flavour
```

The first start opens the device list. Choose the folders for images and devices under Settings before the first download. An image with Google Play needs several gigabytes.

On Linux the first time the device list opens, Forma adds itself to the app menu and links the `forma` command into `~/.local/bin`, unless a `forma` command exists already. If your shell does not find it, add that folder to your `PATH`.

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

Screenshots and recordings take `-o FILE` and, if several devices run, the name of the device. `forma record --time-limit 10` finishes by itself. Both commands print the path of the file. The toolbar of the device window has a button for each. Videos are WebM and at most 4 hours long, a limit of Google's engine.

Forma finds devices in its own folder at every start. `forma scan FOLDER`, or Scan under Settings, also adds the engine and images of an Android SDK, and everything from an older Forma folder, for example after a new installation of the system. It links to the files and copies nothing. Devices of Android Studio are skipped, because they lack the layouts.

A device starts with a quick boot: it continues from the state saved at the last stop. `forma start NAME --cold-boot`, or Cold boot in the device list, boots Android fresh once. Settings turns quick boot off for good, and `--quick-boot` overrides that for one start. Each device runs only once at a time; a second start is refused, also from the other flavour.

A device with a window plays its sound on this computer, a headless one is silent. Settings changes this to always or never, from the next start of a device. A headless device that gets a window later stays silent until it is started again. Recordings have sound in every case.

## Close, minimize, keep running

- **Close** in the toolbar saves and stops the device, like in the Android Emulator.
- **More > Close window, keep running** leaves the device on. Open it again from the device list or with `forma start NAME`.
- The device list opens from the app menu, with **More > Devices and settings** on a device, or with `forma app`. Closing it stops nothing.
- Drag the frame of a device window to move it, and its edges to resize it.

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

`start_device` tells an agent how it can run a device:

| Parameter | Values |
| --- | --- |
| `mode` | `headless` (default), or `window` so that you can watch. `window` also opens a window for a headless device |
| `fresh_boot` | `true` boots Android from the beginning instead of the saved state |
| `save_state` | `false` saves nothing when the device stops |
| `layout` | `phone`, `foldable`, `tablet` or `desktop` |
| `wait_for_boot` | `true` returns only when Android is ready for apps |

The other tools list and download images, create, list and stop devices, change the layout, install an APK, take a screenshot, tap, swipe, type and read logs.

## Licence

Apache-2.0, see [LICENSE](LICENSE). Android is a trademark of Google LLC. Forma is not affiliated with Google.
