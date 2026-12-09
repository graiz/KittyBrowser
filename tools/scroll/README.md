# Measuring scrolling

How closely the page follows a finger on a trackpad, measured the same way
each time so that a change can be compared with what came before. Use a
long page that you scroll for a while, and the same one each time. The
scripts need Python 3.9 or later and nothing else; they are tools for
working on kb, not part of it, and CI doesn't run them. See
"Scrolling" in [docs/ARCHITECTURE.md](../../docs/ARCHITECTURE.md) for what
was found.

1. **Record a scroll.** Run kb with `KB_TRACE` and scroll by hand:

   ```sh
   KB_TRACE=recorded.tsv kb https://example.com
   awk -F'\t' '$2 == "tick"' recorded.tsv > ticks.tsv
   ```

2. **Replay it** into a kb in a new pane, typed in as the terminal would
   send the wheel, and note when each frame reached the terminal:

   ```sh
   REPLAY=ticks.tsv INJECT=run.inject KB_TRACE=run.tsv \
     python3 tools/scroll/relay.py run.log -- kb https://example.com
   ```

   Wait for the page to load, put it back at the top
   (`kb ctl scroll top`), then `touch ticks.tsv.go` to start. The replay is
   over when `run.inject` ends with `done`.

   To measure over ssh, relay `ssh -t host 'KB_TRACE=run.tsv kb URL'`
   instead, and copy `run.tsv` back afterwards.

3. **Score it:**

   ```sh
   python3 tools/scroll/score.py run.tsv run.log 0 run.inject
   ```

   The `0` is the difference between the two machines' clocks in
   milliseconds, when kb ran on another one (its clock less this one's).

Run each case at least twice: a busy terminal or network can stall a run
for a second or more, and the page's own animations differ between runs.

## A slow link

`slowlink.py` runs kb behind a link of a given speed and latency, as a
terminal reached over ssh, or one that forwards to a client elsewhere (Rex
over the network), looks from kb's side. It replays wheel ticks and keys
(`down`, `pageup` and so on) from the same kind of file, passes the user's
typing on even while output waits, and writes the same log as `relay.py`:

```sh
RATE=250000 DELAY=30 REPLAY=scenario.tsv INJECT=run.inject \
  KB_TRACE=run.tsv KB_TRANSFER=pty \
  python3 tools/scroll/slowlink.py run.log -- kb https://example.com
python3 tools/scroll/score.py run.tsv run.log 0 run.inject
```

`RATE` is bytes a second (250000 is 2 Mbit/s), `DELAY` milliseconds one
way, and `BUFFER` the bytes in flight before kb's writes wait (64 KB).
`KB_TRANSFER=pty` keeps frames on the pty: by file, the terminal would read
their pixels from disk, past the link. `score.py` takes keys in the inject
file as no ticks; it counts the page as shown where kb moved it ahead of
Chrome's frame (`predicted` in the trace), too.

