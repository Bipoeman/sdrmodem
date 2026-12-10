//! rigctld-compatible TCP server, one per channel, so Gpredict (and other Hamlib clients) can
//! steer RX/TX frequency for Doppler correction. Frequency commands only (`F`/`f`, `I`/`i`,
//! VFO Main/Sub). Planned for phase P3 — see TODO.md.
