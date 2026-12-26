# OpenRoom / In a New Light

The 5:00 launch film has 7,200 progressive frames at 24 fps, 1920 × 1080 AVC video, a 48 kHz stereo English soundtrack, and burned-in Japanese subtitles. Use the SRT for editing. Enabling it over the finished picture duplicates the captions.

| Time | Sequence |
| --- | --- |
| 00:00 | Night photography, denoise wipe, film looks and gallery |
| 00:14 | OpenRoom, free and open source |
| 00:40 | Connecting a trusted AI app, filtering, comparing, previewing and applying edits |
| 02:00 | AI denoise on ISO 3200 night shots, then the ISO 1250 coast |
| 03:30 | Seven looks on one café, followed by monochrome, Gold 200 and grain |
| 04:15 | Sync and export |
| 04:40 | Gallery and closing invitation |
| 04:52 | Official website and GitHub QR codes |

## Edit and render

Use the root of the extracted source archive on macOS. Media under dist is ignored by Git. The ZIP includes captures, developed photos, lossless detail views, the official startup wordmark, the 52 synthetic voice clips, AAC soundtrack and subtitles. FFmpeg with libx264 needs to be on PATH. The renderer uses the macOS Helvetica Neue and Hiragino Kaku Gothic W6 system fonts.

```sh
python3.12 -m venv .venv
.venv/bin/python -m pip install numpy==2.3.5 opencv-python-headless==5.1.0.95 Pillow==13.0.0 scipy==1.18.1 soundfile==0.14.0
.venv/bin/python promo/launch/score.py
.venv/bin/python promo/launch/render.py
.venv/bin/python promo/launch/check.py
```

The output is `dist/openroom-launch/OpenRoom-Launch.mp4`. For partial rerenders, pass 0, 40, 120 or 210 to render.py, then run render.py join once all four sections exist. The checks cover cue timing, full file decoding, true peak, integrated loudness, frame count, and decoding each QR code throughout the closing shot.

In script.tsv the columns are start time in seconds, English and Japanese. Change captions in column three and rebuild. For new spoken lines, install kokoro-onnx==0.6.1 and put [kokoro-v1.0.onnx and voices-v1.0.bin](https://github.com/thewh1teagle/kokoro-onnx/releases/tag/model-files-v1.0) together. Run `.venv/bin/python promo/launch/speak.py /path/to/models` before rebuilding. The female voice uses 75% af_heart and 25% af_bella at 0.99 speed. The original 120 BPM score, percussion, camera clicks, transitions and ambience are synthesized in score.py. Dialogue levels follow a smoothed speech envelope. The final floating point mix goes through a four-times oversampled limiter before AAC encoding. Check the encoded output after any changes.

## What was captured

The OpenRoom frontend was captured using an isolated sample catalog and simulated backend. The preferences switch, rating filter, selection, comparison, and develop screens use the OpenRoom UI. The demo exercised the frontend MCP dispatch handler. The connection diagram, labels and transitions illustrate what an external AI client can do. No external AI client was connected during capture. No user catalog or actual token was used.

Both ISO 3200 photographs were processed through the OpenRoom AI denoise worker at full strength. The coast uses results at 55% and 100%. Detail views use matching pixel coordinates from the worker's lossless before and after previews. OpenRoom's desktop development engine rendered the film looks, including seven versions of the same café DNG. Zoom, wipes, motion, timing, comparison layouts and sync transitions are editorial. The times on screen do not measure processing performance.

## Credits for publication

The following photographs were developed, cropped and color graded. Some also appear with AI denoise, simulated grain and film looks. The adapted photographs are available under [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/). Keep the credits, changes, links and license with the photos. The master includes author names on the closing card and source URLs in MP4 metadata.

- Ogven, [Café at night](https://discuss.pixls.us/t/cafe-at-night-saturation-vibrance-in-art/50923) and [Snowy evening scene](https://discuss.pixls.us/t/snowy-evening-scene/55415).
- semperit, [Skyline Dresden at night](https://discuss.pixls.us/t/skyline-dresden-at-night/40095).
- Antoine, [Urban Nightscape, Cape Town](https://discuss.pixls.us/t/urban-nightscape-cape-town/16715).
- AdamFromCanada, [Fantastic light over village](https://discuss.pixls.us/t/fantastic-light-over-village/60942).
- mino, [denmark sea sunset](https://discuss.pixls.us/t/denmark-sea-sunset/60101).
- ilia3101, [Shiny beach sunset](https://discuss.pixls.us/t/shiny-beach-sunset/31994).
- 7osema, [Sunset at the beach](https://discuss.pixls.us/t/sunset-at-the-beach/31909).

Stock surf thumbnails in the test catalog are covered by the [Pexels license](https://www.pexels.com/license/). Photo IDs in catalog order are 4321168, 4319883, 35567655, 4611988, 1654485, 35760647, 4319778, 1654502, 32276045, 35567703, 32276034, 35567664, 35567662, 1654494, 4319843, 4784920, 9722462 and 13156301.
