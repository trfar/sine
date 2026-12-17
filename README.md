# Sine

Stream your Jellyfin music library to KEF LSX II speakers. A phone-first web app that browses Jellyfin and drives the speaker over plain unicast HTTP.

## How it works

- One static Rust binary serves the PWA UI and a small REST API on `:8080`.
- Browsing/search/queueing goes through the Jellyfin API; the speaker is controlled via its UPnP (Rygel) SOAP + KEF local HTTP API.
- Audio never passes through the server: Jellyfin streams straight to the speaker, which fetches from `JELLYFIN_LAN_URL`.

## Setup (home server)

The image is prebuilt for amd64/arm64 at `ghcr.io/trfar/sine`.

1. Create a folder with a `compose.yaml`:

   ```yaml
   services:
     sine:
       image: ghcr.io/trfar/sine:latest
       container_name: sine
       restart: unless-stopped
       ports:
         - "8080:8080"
       environment:
         KEF_IP: 192.168.1.x                     # speaker IP on the LAN
         JELLYFIN_URL: http://192.168.1.x:8096   # Jellyfin base URL
         JELLYFIN_API_KEY: your-jellyfin-api-key  # Jellyfin Dashboard → Advanced → API keys
         # JELLYFIN_LAN_URL: http://192.168.1.10:8096
         # ^ only needed if the *speaker* must use a different address to fetch
         #   audio (e.g. Jellyfin is port-mapped); defaults to JELLYFIN_URL
   ```

2. Start it:

   ```sh
   docker compose up -d
   ```

Open `http://<server>:8080` — on a phone, "Add to Home Screen" for the full app.
