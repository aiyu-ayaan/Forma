## v1.0.2 (2027-01-02)

- !fix : AI agents use the device that already runs, in a window (#23)
- fix: wait until the window of another agent is open before sharing its device (#23)
- docs: tell AI agents to use the device that runs, and explain it in Settings and the README (#23)
- fix: start devices of AI agents with a window by default (#23)
- fix: give AI agents the device that already runs while copies are off (#23)
- fix: start a device again instead of returning the engine that is still stopping (#23)

## v1.0.1 (2026-12-29)

- !fix : custom Discord-style title bar and window controls (#19)
- docs: update the Aiyu Store listing

## v1.0.0 (2026-12-27)

The first release of Forma: Android devices in their own compact window, for people, scripts and AI agents.

### Install

- **Linux:** `curl -fsSL https://raw.githubusercontent.com/aiyu-ayaan/Forma/master/scripts/install-linux.sh | sh`, or take the AppImage or the Debian package below. It needs glibc 2.35 or later and KVM.
- **Windows:** `Forma-1.0.0-setup.exe`. It is not signed, so Windows may show a warning.

### What it does

- Downloads Android versions straight from Google and runs them as phone, foldable, tablet or desktop
- Quick boot, screenshots, recordings, extended controls, files, ports and logs
- An MCP server, throwaway copies and `forma.toml` for AI agents and tests
- Sleep for devices that nobody uses, and updates inside the app

### Known limits

- No device has been started on a real Windows computer yet
- Location, fingerprint and loading a snapshot in the Extended controls are not tested yet
- A device window can crash while it closes with an NVIDIA graphics driver; the device itself is not affected

### All changes

- fix: build for Windows on Windows, because the program built on Linux crashed at its start there (#17)
- build: let the install script take a release list from a local server, for tests (#17)
- docs: describe download, updates, releases and licences in the README (#17)
- ci: release from a marker commit through a pull request, like Domus (#17)
- build: make an AppImage, and a script that installs it with its menu entry, logo and command (#17)
- feat: add an About page with the developer and all open source licences, and updates inside the app (#17)
- feat: offer Google's Android CLI as an optional download for AI agents, with updates through Forma (#16)
- feat: let a device that nobody uses go to sleep and wake at the next use (#15)
- fix: forma up saves its snapshot only after Android has settled, because an early one could be damaged (#13)
- feat: reset and pause throwaway copies, and refuse one that does not fit into the memory (#14)
- feat: turn throwaway copies off by default, with a switch and a limit in Settings (#12)
- feat: add forma.toml with plan, up and down, also over MCP and with throwaway copies (#13)
- feat: add throwaway copies that start from a saved state and leave the device unchanged (#12)
- feat: add MCP tools for screen elements, snapshots, crashes, network and location (#11)
- feat: add a Windows installer build and run.sh
- feat: add files, ports, log, storage page, moving and wiping devices, and separate settings per flavour
- docs: rewrite the README with a diagram, screenshots and a section per feature
- fix: show the icon in the dock, and point the menu entry at an AppImage itself
- feat: group the settings in rows, with the free space of each folder and plain choices
- feat: add extended controls for calls, messages, battery, sensors, location, snapshots and clipboard
- fix: size the device window by the height of the monitor, at the start and at least
- feat: show the new size while resizing, and keep the device window within sensible limits
- feat: one engine per device, quick and cold boot, and a handle to move the window
- fix: make the toolbar react to normal clicks, start upright, and show saving and crashes
- feat: play sound only for a device with a window, with a setting for it
- feat: find images and devices that are already in a folder
- feat: take screenshots and record videos from the command line and the toolbar
- build: package Forma for Ubuntu and Debian, in a dev and a prod flavour
- feat: start the default device with forma, and open the list from the app menu
- feat: put the forma command on the PATH at the first start and tighten the window
- fix: follow a layout or rotation that another program set
- feat: let AI agents start devices headless or with a window, and explain the modes
- feat: give each device a compact window and a command line like the emulator's
- feat: add a setting that keeps or drops the device state on stop
- Add .gitattributes to mark agent and claude directories as vendored
- docs: say what works, how to build and how to connect over MCP
- fix: filter device logs before taking the newest lines
- fix: make layouts change Android too and let short taps through
- style: set the line width and format the code
- feat: show the live device screen with touch, keys, layouts and rotation
- feat: start the engine without its window and control devices over MCP
- feat: add the window with versions, progress, devices and settings
- fix: ask Google for plain bytes so a stopped download can resume
- feat: add MCP server with image list, download and progress
- feat: add image catalogue, resumable downloads and device storage
- design: build the Hinge logo, app icon and usage guide
- design: add three logo concepts
- chore: start the Forma repository

