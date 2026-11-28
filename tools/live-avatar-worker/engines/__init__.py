"""Avatar engines. Each one offers:

- ``width``, ``height``: frame size
- ``window_frames``: how many frames of audio it renders at once
- ``speak(samples: float32 16 kHz) -> list[jpeg bytes]``: one frame per 1/fps of audio
- ``idle() -> jpeg bytes``: the next frame while nobody speaks
"""


def load_engine(args):
    if args.engine == "musetalk":
        from .musetalk_engine import MultiProcessEngine, MuseTalkEngine

        import torch

        gpus = torch.cuda.device_count()
        # One process per GPU when there are several (Kaggle's T4 x2).
        return MultiProcessEngine(args, gpus) if gpus > 1 else MuseTalkEngine(args)
    from .mock import MockEngine

    return MockEngine(args)
