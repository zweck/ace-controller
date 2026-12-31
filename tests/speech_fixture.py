"""Small stand-ins for the speech files deployed by the Linux installer."""


def speech_fixture(root):
    speech = root / "ace-speech"
    (speech / "model").mkdir(parents=True)
    (speech / "sherpa-onnx-node").mkdir()
    (speech / "sherpa-onnx-node/package.json").write_text("{}")
    (speech / "node").write_text("#!/bin/sh\nexit 1\n")
    (speech / "node").chmod(0o755)
    for name in ["encoder.int8.onnx", "encoder.int8.weights", "decoder.int8.onnx", "joiner.int8.onnx", "tokens.txt"]:
        (speech / "model" / name).write_text("fixture")
