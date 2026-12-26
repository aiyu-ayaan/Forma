<img src="assets/logo/forma-horizontal.svg" alt="Forma" width="320">

A desktop app that downloads Android system images, runs them and shows the device in its own window. Written in Rust for Linux and Windows.

Forma is a window and device manager around Google's Android Emulator engine. It downloads the engine and the images directly from Google and never redistributes them.

Status: early development. The first version runs on Linux with an x86-64 processor and KVM. Windows is planned and not tested yet.

## What works

- Lists Google's Android versions and marks the recommended one
- Downloads the engine and an image with progress, pause, resume and a checksum check, after you accept Google's licence
- Shows the running device inside the Forma window, with touch, keyboard, buttons, rotation and screenshots
- Switches a running device between Phone, Foldable, Tablet and Desktop
- Installs an APK that you drop on the window
- Lets an AI client do the same over MCP; deleting a device always needs your click in Forma

## Build and run

You need a current stable Rust and, for layouts, APK files and logs, `adb` on the `PATH`.

```sh
cargo run --release
```

Choose the folders for images and devices under Settings before the first download. An image with Google Play needs several gigabytes.

## Control it over MCP

`forma mcp` is an MCP server over standard input and output. It opens no network port. Example for an MCP client:

```json
{
  "mcpServers": {
    "forma": { "command": "/path/to/forma", "args": ["mcp"] }
  }
}
```

## Licence

Apache-2.0, see [LICENSE](LICENSE). Android is a trademark of Google LLC. Forma is not affiliated with Google.
