<p align="center"><img src="docs/images/banner.png" alt="Immich Desktop: your own photo server, no Docker" width="100%"></p>

# Immich Desktop

Run your own [Immich](https://immich.app) photo server on your computer, without Docker or a terminal. Your photos stay on your machine, and the Immich app on your phone connects to it over your home network.

![Immich Desktop's overview, shown with sample data](docs/images/screenshot.png)

## Download

Get it from the [latest release](https://github.com/emrisca/immich-desktop/releases/latest).

- **Windows:** the file ending in `x64-setup.exe`. Windows may say it protected your PC: choose **More info**, then **Run anyway**.
- **Mac with Apple silicon:** the `.dmg`. The first time, right-click the app and choose **Open**.

The downloads are large because everything the server needs is included.

## Get started

1. Open the app and create your account.
2. If Windows asks about the firewall, allow it on private networks so your phone can connect.
3. In the Immich app on your phone, enter the address the desktop app shows, or scan its code.

## What it does

- Starts the database and server for you, and restarts them if they stop
- Opens the Immich photo library inside the app
- Imports photos, or watches a folder and uploads new ones
- Keeps running in the tray when you close the window, and can start when you sign in
- Backs up the database daily while it runs, and restores from Immich's Maintenance page
- Searches photos by what is in them, where the machine learning service is included

**Backups cover the database, not your photos.** Keep your own copy of the library folder.

This is an independent project, not made or supported by the Immich team.

## More

- [Building it yourself and how it works](docs/development.md)
- [What changed in each release](docs/release-notes.md)
- [License details](docs/licensing.md) and [notices](NOTICE)

## License

[AGPL-3.0](LICENSE), the same as Immich.
