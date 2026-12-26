"""Optional regeneration of the voice stems with Kokoro ONNX v1.0."""

import re
import sys
from pathlib import Path

import soundfile as sf
from kokoro_onnx import Kokoro

models = Path(sys.argv[1])
out = Path("dist/openroom-pv/voice")
out.mkdir(parents=True, exist_ok=True)
speaker = Kokoro(str(models / "kokoro-v1.0.onnx"), str(models / "voices-v1.0.bin"))
voice = 0.7 * speaker.get_voice_style("am_michael") + 0.3 * speaker.get_voice_style("am_fenrir")
script = Path(__file__).with_name("OpenRoom-PV-03.md").read_text()
for start, end, line in re.findall(r"^\| (\d+)–(\d+) \| [^|]+ \| ([^|]*) \|", script, re.MULTILINE):
    if not line.strip():
        continue
    words = line.replace("OpenRoom", "Open Room").replace("RAW", "raw")
    words = words.replace("JPEG, PNG, or TIFF", "jay-peg, P N G, or tiff")
    track, rate = speaker.create(words, voice, speed=0.96, sentence_pause=0.32)
    print(start, round(len(track) / rate, 2), words, flush=True)
    sf.write(out / f"{start}.wav", track, rate, subtype="PCM_24")
