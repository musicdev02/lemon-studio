# PulseAudio stream teardown patch

The library source comes from the crates.io release of pulseaudio 0.3.2, upstream commit
`dc9c95f3d5f9c05fd962e7d0a028233ab42d8abc` in colinmarc/pulseaudio-rs. The MIT license and
copyright notice are in [LICENSE.md](LICENSE.md). This copy includes the library source and
runtime manifest. Upstream examples, development dependencies, and test audio are omitted.

Lemon Studio changes `src/client/reactor.rs` to retire playback and recording stream state on the
server's killed-stream notifications. Explicit playback deletion also releases local state before
waiting for the server reply. When the server has already removed the stream, it may answer
`NoEntity` to deletion. The local state owns the EOF sender that CPAL's output worker waits for
during shutdown.

The Linux audio transport should return to the registry release once upstream ships this fix.
