# Introducing OpenRoom

The 60-second master is `dist/openroom-pv/OpenRoom-PV.mp4`. It has Japanese captions burned into the 1920 × 1080 image and an English stereo soundtrack. The opening product-name cue appears as the startup logo. The final four seconds show fixed QR codes for the [official site](https://deepdive.boats/) on the left and [GitHub repository](https://github.com/wandering-beans/OpenRoom) on the right. OpenCV generates and checks both codes locally. Run `node promo/storyboard.mjs` after rendering to regenerate the storyboard from the film.

## Render the film

Use the root of the extracted source archive or the project root on macOS. The archive includes the captured screens, processed photos, clips, voice stems and mix. The repository ignores these local media files under `dist/openroom-pv/`. Use Python 3.12, FFmpeg with libx264 on PATH, and the system fonts Helvetica Neue and Hiragino Kaku Gothic W6.

```sh
python3 -m venv .venv
.venv/bin/python -m pip install numpy==2.3.5 opencv-python-headless==5.1.0.95 Pillow==13.0.0 scipy==1.18.1 soundfile==0.14.0
.venv/bin/python promo/sound.py
.venv/bin/python promo/render.py
```

To change the narration, edit the English column of `promo/OpenRoom-PV-03.md` and the corresponding captions in `promo/OpenRoom.ja.srt`. Install `kokoro-onnx==0.6.1` in the same environment. Put [kokoro-v1.0.onnx and voices-v1.0.bin](https://github.com/thewh1teagle/kokoro-onnx/releases/tag/model-files-v1.0) together in a local folder and run `.venv/bin/python promo/narrate.py /path/to/models`. Check the cue lengths against the starts in `sound.py`, then rerun the two production scripts. The mix uses the am_michael and am_fenrir synthetic voices. The music, shutter sounds, sweeps and surf ambience are synthesized in `sound.py`.

## Footage and demonstrations

- [Roman Odintsov, Close-up of People Surfing](https://www.pexels.com/video/close-up-of-people-surfing-4927244/) supplies the first 1.7 seconds of motion. Every subsequent photo is a photographic still.
- [Mateo Franciosi](https://www.pexels.com/photo/dynamic-surfer-riding-impressive-ocean-wave-32276045/) photographed the main edit and the two linked zoom shots ([left](https://www.pexels.com/photo/exciting-surfing-action-on-ocean-waves-35567659/), [right](https://www.pexels.com/photo/dynamic-surfing-action-on-ocean-waves-35567662/)). Other full-screen stills include [Jess Loiterton](https://www.pexels.com/photo/people-surfing-on-the-beach-4318913/) and [Tommy Pierucki](https://www.pexels.com/photo/dynamic-barrel-wave-captured-on-hawaiian-coast-29275768/).
- Library photo IDs on [Pexels](https://www.pexels.com/license/) in catalog order (1–24) are 4318913, 4319843, 4319849, 4319883, 4321168, 4611988, 4784090, 29275768, 1654485, 1654494, 1654502, 32276034, 35567655, 35567662, 35567659, 32276045, 35567657, 35567664, 35567703, 35760647, 4319778, 4784920, 9722462, 13156301. Remaining thumbnails reuse this set. Additional photographers include Guy Kawasaki, Byron Sullivan and Ray Bilcliff.
- The opening and closing use the startup screen’s transparent wordmark at its native size (`desktop/ui/public/branding/openroom-wordmark.png`). UI images come from the built OpenRoom frontend with an isolated in-memory catalog of stock frames. Only the app viewport was captured.
- The RAW controls are illustrated using JPEG photographs. The graded stills were exported with the OpenRoom development engine. Camera moves, linked pan, brush reveal, intermediate adjustments, comparisons and multi-image transitions are composited for the film. The edit timing does not measure application performance.
