# Restart capture on repeating system audio gaps

A tap can keep delivering audio with exactly the same samples missing
every 512 positions. The spectral check takes tens of seconds to act.

In `crates/steno-audio/src/realtime/lane_health.rs`, compare the
occupied positions of complete 512-sample periods across frame boundaries.
Require 64 matching periods (683 ms) with 64 to 192 occupied positions
and at least eight periods at or above −55 dBFS. A quiet tail can confirm
the pattern. Keep a confirmed fault visible until the capture restarts
so a backlog cannot hide it between watch ticks.
Silence, isolated clicks and gaps that move around cannot establish it.

Return the existing noise verdict. The session restarts once and warns
once if either check fires again. Keep the processing thread free of
allocations and locks. Test with synthetic signals at different offsets,
including quiet, intermittent and shifting patterns.
