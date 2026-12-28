# Wings against Hermes Desktop

One command measures both apps on the same synthetic gateway and writes a table:

```sh
export WINGS_BENCH_WINGS=<wings-bench-driver>      # built from tools/bench/wings-driver
export WINGS_BENCH_DESKTOP=<hermes-agent checkout> # with apps/desktop built (node scripts/build.mjs)
export WINGS_BENCH_ELECTRON=<electron binary>      # the version that checkout pins
python3 tools/bench/compare.py --out results --runs 3 --label "$(git rev-parse --short HEAD)"
```

`--groups everyday` takes about 2 minutes a run and covers start, chats, scrolling, reconnect and pages. `busy` and
`undrawn` add typing, a long reply and 20 subagents, `quiet` adds the 5-minute idle runs. `--plain` uses a gateway without
gzip, ETag and socket compression. `--apps wings` leaves Desktop out, which is enough to compare two Wings builds.

It needs Python with numpy and Pillow, Node, Xvfb and Mesa's lavapipe driver. Each app gets a throwaway home and
`HERMES_HOME`, and everything except the mock gateway is behind a dead proxy. Only one Desktop runs at a time; set
`WINGS_BENCH_LOCK` to a file shared with other tools that start one.

## Building the Wings driver

The Linux build of Wings has no window system compiled in, so `wings-driver` runs the same app code on a small GPUI
platform of its own. Build it with the workspace's own versions:

```sh
cd tools/bench/wings-driver && cp ../../../Cargo.lock . && cargo build --release --offline
```

## Reading the numbers

- Requests, socket calls and bytes come from the gateway side and hold on any computer.
- Processor time without drawing leaves out the threads that only turn drawing commands into pixels. It holds roughly.
  Wings numbers marked `*` still contain the copying of finished frames, so the real ones are lower.
- Milliseconds, screen updates and memory include software drawing. They do not hold on a Mac. Compare them only with
  numbers from the same computer, and use the median: other work on the machine moves them.
- Wings shows Settings, Skills and Plugins in the system's web view, which its Linux build lacks. Use `mac-compare.sh`.

`mac-compare.sh <label> <seconds>` reads processes, processor time, memory and traffic of both apps on a Mac. It changes
nothing.
