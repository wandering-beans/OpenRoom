# OpenRoom / Tidal Light

The five-minute master is `dist/openroom-film/OpenRoom-5min.mp4`. It has 7,200 frames at 24 fps, 1920 × 1080 AVC video, a stereo English soundtrack at 48 kHz and Japanese captions in the picture. The matching SRT is for editing and accessibility workflows. Enabling it during playback will duplicate the captions.

## Rebuild on macOS

Work from the root of the extracted archive or project. The archive supplies the startup wordmark, UI captures, processed photos, voice stems, subtitle file and mix. Local media under `dist` is ignored by Git. Install FFmpeg with libx264 on PATH. The renderer uses the system fonts Helvetica Neue and Hiragino Kaku Gothic W6.

```sh
python3.12 -m venv .venv
.venv/bin/python -m pip install numpy==2.3.5 opencv-python-headless==5.1.0.95 Pillow==13.0.0 scipy==1.18.1 soundfile==0.14.0
.venv/bin/python promo/film/score.py
.venv/bin/python promo/film/film.py
.venv/bin/python promo/film/check.py
```

The dialogue file has three tab-separated columns giving start time in seconds, spoken English and the Japanese subtitle. Edit the third column for subtitle changes, then rebuild. To replace the spoken lines, install kokoro-onnx==0.6.1 and place [kokoro-v1.0.onnx and voices-v1.0.bin](https://github.com/thewh1teagle/kokoro-onnx/releases/tag/model-files-v1.0) in one folder. Run `.venv/bin/python promo/film/speak.py /path/to/models` before rebuilding. The synthetic voice blends af_heart (75%) with af_bella (25%). The score script generates the piano, pads, surf, camera sounds and voice mix.

For a partial render after the first build, pass 0, 100 or 210 to film.py for the three sections, then pass join. The check script verifies caption alignment with the stems, frame count, frame rate and both QR destinations throughout the last eight seconds.

## Demonstration

The first 100 seconds follow the photographer from an MCP request to a shadow adjustment. Captures use the OpenRoom front end with a staged catalog and its MCP dispatch handler. The English voice and external assistant panel are scripted overlays. There was no live connection to an external AI service or microphone. Pan, zoom, comparison, transitions and synchronized edits are composited. The timing is editorial.

From 01:40 to 03:30, the original Sony ISO 1250 RAW and the OpenRoom AI denoise results at strengths 100% and 55% appear at matching positions. The desktop denoise worker produced the DNG. The lossless files before.png, full.png and after.png supply the detail views. From 03:30 the OpenRoom development engine supplies seven film looks and the final Gold 200 edits with grain set to zero. The media folder includes the processed photos and recipes. Original camera files and model weights are separate downloads.

## Photo credits for publication

The following photographs were developed, cropped and color graded. The main photo also appears with noise reduction and simulated grain. The adapted photographs are available under [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/). Retain attribution, source links, notice of changes and license when sharing them. The closing card and MP4 metadata also carry credits.

- mino, [denmark sea sunset](https://discuss.pixls.us/t/denmark-sea-sunset/60101), PIXLS.US. Main edit.
- ilia3101, [Shiny beach sunset](https://discuss.pixls.us/t/shiny-beach-sunset/31994), PIXLS.US. Pier.
- 7osema, [Sunset at the beach](https://discuss.pixls.us/t/sunset-at-the-beach/31909), PIXLS.US. Rocks.

Additional surf thumbnails in the staged catalog appear under the [Pexels license](https://www.pexels.com/license/). Photo IDs in catalog order are 4318913, 4784090, 4321168, 29275768, 4319883, 35567659, 4319849, 35567655, 4611988, 1654485, 35760647, 4319778, 1654502, 32276045, 35567703, 32276034, 35567664, 35567662, 1654494, 4319843, 4784920, 9722462 and 13156301.
