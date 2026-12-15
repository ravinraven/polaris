# Playing on Cast devices

Polaris can play music on devices that support Google Cast: Chromecast, Google TV, Nest and Google Home speakers and displays, and TVs and speakers with Google Cast built in. The server does the casting: it finds the device, tells it what to play, and the device fetches the songs from Polaris by itself. A web page or app only asks for it, and can be closed afterwards.

## Enabling it

Casting is **off by default**. An administrator turns it on:

- with the `chromecast_enabled` setting, in the configuration file:

  ```toml
  chromecast_enabled = true
  ```

- or with `PUT /api/settings` and `{ "chromecast_enabled": true }`.

While it is off, the cast endpoints answer `404` and Polaris does not look for devices on the network.

## What it needs

- **Polaris and the device must be on the same network**, with nothing in between that blocks multicast discovery (mDNS) or local traffic. Guest networks and separate VLANs usually do. If devices are not found, list them by address, see below.
- **The device must be able to reach Polaris.** It fetches songs from `http://<address of this server>:<port>`. Polaris works out that address by looking at which of its network interfaces leads to the device. Make sure a firewall on the server allows connections to Polaris's port from the device.
- **In a container**, use host networking (`--network host`), or the device will not be discovered and Polaris will not know its own address on the network. With published ports only, set `chromecast_devices` and `chromecast_base_url` as described below.
- **Polaris must not be bound to `127.0.0.1` only** (the `--bind-address` option), or no device will be able to reach it.

## Settings

The setting names still start with `chromecast_`, so existing configuration files keep working. All of these go in the [configuration file](CONFIGURATION.md). Only `chromecast_enabled` can also be changed through the API.

```toml
chromecast_enabled = true

# Devices to offer even if they cannot be discovered, as `address`, `address:port` or
# `name=address[:port]`. Only IP addresses are accepted. The port defaults to 8009.
chromecast_devices = ["Kitchen=192.168.1.42", "192.168.1.43"]

# The address devices use to reach Polaris, if it cannot be worked out (for example behind
# a container's network or a reverse proxy). It must be reachable from the device without
# a login, and `http` links are fine.
chromecast_base_url = "http://192.168.1.10:5050"
```

## Using it

The cast endpoints are documented in the interactive API documentation of your server (`/api-docs`, under *Cast*). In short:

| | |
| --- | --- |
| `GET /api/cast/devices` | Devices that can be played on. Discovery starts with the first call, so a device can take a few seconds to show up. |
| `POST /api/cast/sessions` | Plays songs (`paths`, starting at `index`) on a device (`device_id`). What the device was playing is replaced. Songs the device cannot play are left out and listed in `skipped`. |
| `GET /api/cast/sessions` | What is being cast: your own casts, or everyone's for administrators. |
| `GET /api/cast/sessions/{device_id}` | State, current song, position and volume of a cast. A cast that ended stays visible for two minutes, with the reason if it failed. |
| `POST /api/cast/sessions/{device_id}/control` | `play`, `pause`, `next`, `previous`, `jump`, `seek`, `volume`, `mute`. |
| `DELETE /api/cast/sessions/{device_id}` | Stops playing. |

```sh
TOKEN=...   # from POST /api/auth
curl -H "Authorization: Bearer $TOKEN" http://localhost:5050/api/cast/devices
curl -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"device_id": "<id>", "paths": ["my_music/song.flac"]}' \
  http://localhost:5050/api/cast/sessions
```

Starting a cast answers right away: the device is reached in the background, so the state is usually `Connecting` at first. Poll the session to follow it.

## From the web interface

The web interface ([polaris-web](https://github.com/ravinraven/polaris-web)) has a cast button next to the volume. It offers two ways to play:

- **From the server**: the devices listed above. The server plays, the page only shows what is playing and sends commands. It keeps playing when the page is closed, and a page opened later picks the cast up again if the queue is the same. Shuffle and repeat are not used, and changing the queue while casting gives the device the new queue.
- **From this browser**: the page tells a device what to play with Google's casting script, which is loaded from Google's servers the first time you choose this. It needs Chrome or Edge, and a page served over HTTPS or opened as `localhost`. Playback stops when the page is closed. The device fetches songs with a link that carries the page's session token, so the page has to be open at an address the device can reach: set it in *Settings, Preferences* if the page is open as `localhost`.

Administrators turn casting from the server on in *Settings, Cast*.

## Which files can be played

Devices play `mp3`, `m4a`/`m4b` (AAC), `flac`, `ogg` and `opus` (Ogg), `wav` and `webm`. Songs in other formats (`ape`, `mpc`, `aif`/`aiff`, `mka`) are skipped, since Polaris does not transcode. A song that the device still fails to play is skipped on the device, and the cast goes on with the next one.

The device is given the first songs of the queue and Polaris adds the following ones as it plays (devices only take small messages), so a cast of a few thousand songs works. A single cast holds at most 2000 songs.

## Who can do what

- A cast belongs to the user who started it. Other users cannot see, control or stop it, and cannot take the device over while it is in use. Administrators can do all of that.
- A device plays one cast at a time. Starting a new one replaces the previous one.
- Casting does not reuse the user's login on the device. Each cast has its own random token in the links it gives to the device. The token only opens the songs and covers of that cast and stops working when the cast ends. The links are not behind the usual authentication, since devices cannot send credentials, so treat the token like a password for as long as the cast lasts. Polaris does not write query strings to its log.
- The connection to a device does not check the device's certificate: devices use certificates from a private Google authority, which cannot be verified like a website's. Nothing secret is sent to the device. Only use this on a network you trust.

## What has and has not been verified

The protocol (messages, queue handling, TLS handshake with a certificate nobody vouches for) and the cast endpoints are covered by automated tests against a stand-in for a device that speaks the same protocol. Device discovery was checked with real mDNS announcements on the local machine (`cargo test -- --ignored`).

Not verified: **playback on a real Cast device.** No device was available during development, so behaviors that only a real device shows (how it reports its state, how it reacts when it is busy with another app, which formats a given model refuses) have not been seen. Gapless transitions between songs depend on the device. Reports of what works and what does not are welcome.
