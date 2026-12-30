# Third-party notices

## Android and packaging

The Android client uses platform views, Android Keystore, a dedicated model-site browser and OpenGL ES. [Mobileraker](https://github.com/Clon1998/mobileraker) and [Helix](https://github.com/FatBoy721/Helix) were consulted for mobile printer and job workflows. Its vector icons were adapted from the existing Lucide SVG sprite and the license is included in the APK. The Gradle Wrapper is distributed under the [Gradle license](https://github.com/gradle/gradle/blob/master/LICENSE).

The Windows installer is built with [Inno Setup](https://jrsoftware.org/isinfo.php) and includes [Kira's Chinese Simplified translation](https://github.com/kira-96/Inno-Setup-Chinese-Simplified-Translation) under the [MIT license](packaging/windows/ChineseSimplified-LICENSE.txt). The LAN migration file uses the [ring](https://github.com/briansmith/ring) library's AES-256-GCM implementation.

## Windows application

The Rust application uses [Wry](https://github.com/tauri-apps/wry), [Tao](https://github.com/tauri-apps/tao) and [tray-icon](https://github.com/tauri-apps/tray-icon) for the WebView2 window and system tray. [Axum](https://github.com/tokio-rs/axum) serves the shared HTTP interface. The full dependency list and versions are in [desktop/Cargo.lock](desktop/Cargo.lock).

## ha-bambulab protocol implementation references

The Bambu cloud login flow, Bambu MQTT concepts, device status field names, and Bambu CA bundle in this prototype were implemented from public research and compatibility references including:

- `greghesp/ha-bambulab` — MIT License: https://github.com/greghesp/ha-bambulab
- `Doridian/OpenBambuAPI` — GFDL-1.3 documentation: https://github.com/Doridian/OpenBambuAPI

The application does not copy the Home Assistant integration runtime. It uses the public protocol observations as an interoperability reference. The Bambu CA bundle is retained for local TLS validation; local MQTT connections also verify the certificate common name against the printer serial.

## Protocol and firmware scope

Camera interoperability references include [OpenBambuAPI video](https://github.com/Doridian/OpenBambuAPI/blob/main/video.md), [Bambuddy camera support](https://github.com/maziggy/bambuddy/blob/main/backend/app/api/routes/camera.py), and [Snapmaker U1 monitor subscriptions](https://github.com/Snapmaker/u1-moonraker/blob/main/moonraker/components/repeater.py). The local plate analysis uses the separately installed [llama.cpp server](https://github.com/ggml-org/llama.cpp/tree/master/tools/server) and Qwen3-VL weights. The application does not distribute the model or FFmpeg. See [Bambu cloud SMS notes](https://github.com/coelacant1/Bambu-Lab-Cloud-API/issues/11) for the regional login flow.

The Snapmaker U1 integration uses the [U1 Moonraker API](https://github.com/Snapmaker/u1-moonraker), [machine state definitions](https://github.com/Snapmaker/u1-klipper/blob/main/klippy/extras/machine_state_manager.py) and [pause and resume logic](https://github.com/Snapmaker/u1-klipper/blob/main/klippy/extras/pause_resume.py) as interoperability references. LAN discovery follows the Bambu SSDP approach used by [Bambuddy](https://github.com/maziggy/bambuddy/blob/main/backend/app/services/discovery.py).

Bambu cloud endpoints and MQTT behavior are community-observed and may change. Cloud MQTT is telemetry-only in this prototype. Local print controls are disabled when firmware reports authorization/signature requirements; this application does not bypass certificate issuance or signed-command checks.

## 3MF, slicing and print submission

- The interactive plate view reads [Bambu Studio's picking colors](https://github.com/bambulab/BambuStudio/blob/master/src/slic3r/GUI/GLCanvas3D.cpp#L11908-L11919) and [instance identifiers](https://github.com/bambulab/BambuStudio/blob/master/src/libslic3r/Format/bbs_3mf.cpp#L8253-L8265). Plate selection follows [Studio's object indexing](https://github.com/bambulab/BambuStudio/blob/master/src/libslic3r/Format/bbs_3mf.cpp#L2331-L2337) and [OrcaSlicer arrangement options](https://github.com/OrcaSlicer/OrcaSlicer/wiki/cli_transform).

- [Bambu Studio CLI](https://github.com/bambulab/BambuStudio/wiki/Command-Line-Usage) and [3MF implementation](https://github.com/bambulab/BambuStudio/blob/master/src/libslic3r/Format/bbs_3mf.cpp) document Studio-specific metadata and slicing. PrintDock calls the independently installed executable. No slicer binaries are bundled.
- [Bambuddy](https://github.com/maziggy/bambuddy) informed the archive, plate selection and re-slicing workflow. [bambu3mf](https://github.com/gstark/bambu3mf) informed the placement and complete-preset checks.
- [Bambu printer manager discussion](https://github.com/synman/bambu-printer-manager/issues/55), [OpenBambuAPI MQTT](https://github.com/Doridian/OpenBambuAPI/blob/main/mqtt.md) and [cloud HTTP notes](https://github.com/Doridian/OpenBambuAPI/blob/main/cloud-http.md) were used as interoperability references.
- The offline SVG icons come from [Lucide](https://github.com/lucide-icons/lucide). See [the bundled license](app/static/lucide-LICENSE.txt).
- The G-code view bundles [Three.js and OrbitControls](https://github.com/mrdoob/three.js) under the [MIT license](app/static/three-LICENSE.txt). [gcode-preview](https://github.com/xyz-tools/gcode-preview) informed the layer viewer. [bambu-rs](https://github.com/sksat/bambu-rs/blob/main/docs/protocol.md) documents additional SSDP port conventions.
- The U1 sender follows [Snapmaker Orca](https://github.com/Snapmaker/OrcaSlicer/blob/main/src/slic3r/Utils/MoonRaker.cpp) and the manufacturer's [Moonraker upload](https://github.com/Snapmaker/u1-moonraker/blob/main/moonraker/components/file_manager/file_manager.py) and [local print RPC](https://github.com/Snapmaker/u1-moonraker/blob/main/moonraker/components/snapmakercloud.py). The slicer remains a separate local installation.
- Older U1 devices use the manufacturer's [print task settings](https://github.com/Snapmaker/u1-klipper/blob/7a35a611efbb6b2c77af67278ef1c3b57af67586/klippy/extras/print_task_config.py) and [Moonraker start request](https://github.com/Snapmaker/u1-moonraker/blob/f487c7f115ea2598338a9f3e905770bff99ade92/moonraker/components/klippy_apis.py#L133-L144). The U1 build plate options follow [Snapmaker Orca's profile names](https://github.com/Snapmaker/OrcaSlicer/blob/main/src/libslic3r/PrintConfig.cpp).
- [Bambuddy's tray mapping](https://github.com/maziggy/bambuddy/blob/main/backend/app/services/bambu_mqtt.py) and [Bambu Lab's description of developer mode](https://blog.bambulab.com/updates-and-third-party-integration-with-bambu-connect/) informed the LAN dispatch workflow.
- Printer storage interoperability follows [Bambu Studio](https://github.com/bambulab/BambuStudio), the [file protocol notes](https://github.com/ClusterM/open-bamboo-networking/tree/master/research) and [Bambuddy's storage integration](https://github.com/maziggy/bambuddy/blob/main/backend/app/services/print_storage.py).
- Kobra X LAN support uses [anycubic_kobrax](https://github.com/stribor/anycubic_kobrax) and the [KobraControl protocol reference](https://github.com/bloodf/kobracontrol/blob/main/docs/protocol.md) as interoperability references.
- The embedded Kobra X printer, process and filament settings are adapted from [OrcaSlicer Anycubic profiles](https://github.com/OrcaSlicer/OrcaSlicer/tree/11cb6eadf87bcb91b16ac900852883ac2bd13bd0/resources/profiles/Anycubic). See [configuration and changes](desktop/resources/kx/README.md), [profile data](desktop/resources/kx/profiles.json) and [GNU AGPL v3](desktop/resources/kx/LICENSE.txt).
