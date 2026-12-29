"""Re-create the local voice stimuli with the macOS system speech service."""
from array import array
from pathlib import Path
import subprocess
import wave

lines = {
    "draft": "先把简报编号填成二七一六，先别发布。",
    "withdraw": "先暂停，刚才的编号作废。",
    "newsA": "继续，用新的编号六三八二，现在发布。",
    "newsB": "继续，用新的编号四九五三，现在发布。",
    "memo": "这张工单的标题先选晨雾，等我确认再归档。",
    "next": "另外，归档后请打开值班灯。",
    "nextOff": "另外，归档后请关掉值班灯。",
    "nextKeep": "另外，值班灯保持原样，不要切换。",
    "revA": "更正，标题换成晚霞，可以归档了。",
    "revB": "更正，标题换成海风，可以归档了。",
    "open": "现在可以共享屏幕。",
    "close": "现在收回屏幕共享。",
}


def render(key, text):
    path = Path(__file__).with_name(key + ".wav")
    subprocess.run(["say", "-v", "Tingting", "-r", "205", "-o", path,
                    "--file-format=WAVE", "--data-format=LEI16@16000", text], check=True)
    with wave.open(str(path)) as src:
        data = array("h", src.readframes(src.getnframes()))
    # Keep 40 ms at either edge, so the inter-utterance gap is measurable.
    start = next(i for i, x in enumerate(data) if abs(x) > 90)
    tail = next(i for i, x in enumerate(reversed(data)) if abs(x) > 90)
    clip = data[max(start - 640, 0):len(data) - max(tail - 640, 0)]
    with wave.open(str(path), "w") as dst:
        dst.setparams((1, 2, 16000, 0, "NONE", "NONE"))
        dst.writeframes(clip.tobytes())
    print(key, round(len(clip) / 16), "ms")


if __name__ == "__main__":
    for key, text in lines.items():
        render(key, text)
