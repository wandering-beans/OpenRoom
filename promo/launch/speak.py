"""Generate the English voice stems with the auditioned Kokoro voice."""

import sys
from pathlib import Path

import soundfile as sf
from kokoro_onnx import Kokoro

p = Path(sys.argv[1])
out = Path("dist/openroom-launch/voice")
out.mkdir(parents=True, exist_ok=True)
k = Kokoro(str(p / "kokoro-v1.0.onnx"), str(p / "voices-v1.0.bin"))
voice = 0.75 * k.get_voice_style("af_heart") + 0.25 * k.get_voice_style("af_bella")
end = 0
for i, row in enumerate(
    Path(__file__).with_name("script.tsv").read_text().splitlines()
):
    t, en, jp = row.split("\t")
    words = (
        en.replace("ISO", "I S O")
        .replace("PNG", "P N G")
        .replace("TIFF", "tiff")
        .replace("OpenRoom", "Open Room")
        .replace("JPEGs", "jay-pegs")
    )
    audio, sr = k.create(words, voice, speed=0.99, sentence_pause=0.26)
    assert float(t) >= end + 0.18, (i, end, t)
    end = float(t) + len(audio) / sr
    print(i, t, round(end, 2), en, flush=True)
    audio *= min(1, 0.91 / max(abs(audio)))
    sf.write(out / f"{i:02}.wav", audio, sr, subtype="PCM_24")
