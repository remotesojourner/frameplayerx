# 3D from flat videos: an experiment

Shows a flat 2D film in 3D by working out each frame's depth while it plays,
asked for in [#336](https://github.com/remotesojourner/frameplayerx/issues/336).
Tried on the headset on 25 December 2026 and set aside: it kept up with 4K
films, but outlines looked bad. This branch isn't for merging. It is here for
when a [PC version](https://github.com/remotesojourner/frameplayerx/issues/246)
has a graphics card with room for a better model.

## How it works

1. A frame still waiting in the player's queue is drawn small and read back
   (`fs_depth_input` in `scene.wgsl`, `Depth3d` in `depth3d.rs`).
2. [ZipDepth](https://github.com/fabiotosi92/ZipDepth) works out its depth, on
   a Vulkan device of its own at low priority, so the headset's drawing goes
   first (`fpdepth.cpp`, with [ncnn](https://github.com/Tencent/ncnn)).
3. `depth_map.rs` steadies the depth from frame to frame, lines its edges up
   with the picture's at 1024x576, and works out how far along each row each
   eye reads.
4. The eye passes read those shifts as one texture when the frame is shown
   (`in_depth` in `scene.wgsl`). Subtitles stay on the screen.

The switch is Show in 3D in the adjust panel's Format tab, for flat 2D videos
up to 4K. Depth is set as an angle at the viewer's distance, so it looks the
same on a near screen and in a cinema; the farthest things are never farther
apart than the eyes.

## What we found

Worn, at 120 Hz with 3744x3744 pixels an eye and foveation on High:

| Build | Model's time | Frames with depth in time |
|---|---|---|
| First: 512x288, no depth shown when late | 60-130 ms | 0-25% |
| Second: 384x224, the nearest frame's depth when late | 21-46 ms | 94-100% (4K 24 fps) |

- **Edges are what failed.** At 384x224 the outlines of hair, hands and
  shoulders are guesses, and lining them up with the picture leaves them
  ragged. Moving a person forward also uncovers background the film doesn't
  have, which is stretched to fill the gap. Close-ups show both the most.
- **Measure with the headset's load.** Without it the first model took 21 ms,
  and the 3D that worked in every test was off for most of what was watched.
  `FPX_LOAD=1` makes `--preview` draw every eye picture anew at 120 Hz; with
  `--size 4800` the model took as long as it did worn.
- 60 fps videos always get an earlier frame's depth, about 0.1 s behind.
- 8K 60 fps dropped frames and reached 89 °C with the first build, so videos
  above 4K are left out. In a few minutes of 4K the first build reached
  75-80 °C and the second 58-65 °C; a whole film was never tried.
- The model barely gains from fewer pixels under load: 320x192 was no faster
  than 384x224. Cutting its work into fewer pieces helps a little (54 ms in
  six, 49 ms in two, 44 ms in one).

## Coming back to it

- Start with the edges: a larger model, depth at the picture's own detail, and
  real filling-in of what a person hides. If those don't look good on a paused
  close-up, speed doesn't matter.
- More frames in the queue give the model longer: three are 125 ms at 24 fps,
  but 50 ms at 60 fps.
- **Licence:** ZipDepth's code and weights are MIT, but it was trained on the
  output of Depth Anything V2 Large, which is CC BY-NC 4.0. Ask its authors
  before releasing anything with it. The weights aren't in this branch.
- The Moonlight fork named in the issue is GPL-3.0. Nothing here comes from it.

## Building

`tools/depth3d/build.sh` fetches ZipDepth and ncnn at the versions used and
builds the library and the model into `frame/` and `pc/`. The player looks for
them in `depth/` beside its binary, or in `FRAMEPLAYERX_DEPTH_DIR`; without
them the switch does nothing.

| Variable | Effect |
|---|---|
| `FRAMEPLAYERX_DEPTH_SIZE` | `384x224` (default), `512x288` or `320x192`; build it with `SIZES="384x224 512x288"` |
| `FRAMEPLAYERX_DEPTH_SLICES` | Pieces the model's work is cut into |
| `FPD_PRIORITY=normal` | No low priority for the model |

How it kept up is logged every 10 seconds ("3D from 2D: ...").
