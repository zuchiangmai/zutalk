//! Consolidated integration test suite for `zutalk-core`.

#[path = "../bench/mod.rs"]
pub mod bench;
#[path = "../common/mod.rs"]
pub mod common;
#[path = "../hub/mod.rs"]
pub mod hub;

#[path = "../adopt.rs"]
mod adopt;
#[path = "../app.rs"]
mod app;
#[path = "../audio.rs"]
mod audio;
#[path = "../audio_export.rs"]
mod audio_export;
#[path = "../callback.rs"]
mod callback;
#[path = "../city.rs"]
mod city;
#[path = "../clock.rs"]
mod clock;
#[path = "../codec.rs"]
mod codec;
#[path = "../durable.rs"]
mod durable;
#[path = "../export.rs"]
mod export;
#[path = "../find.rs"]
mod find;
#[path = "../frame.rs"]
mod frame;
#[path = "../fuzz_invariants.rs"]
mod fuzz_invariants;
#[path = "../glossary.rs"]
mod glossary;
#[path = "../harness_ast.rs"]
mod harness_ast;
#[path = "../host.rs"]
mod host;
#[path = "../identity.rs"]
mod identity;
#[path = "../keep.rs"]
mod keep;
#[path = "../keys.rs"]
mod keys;
#[path = "../knowledge.rs"]
mod knowledge;
#[path = "../lang.rs"]
mod lang;
#[path = "../lines.rs"]
mod lines;
#[path = "../listen.rs"]
mod listen;
#[path = "../live.rs"]
mod live;
#[path = "../liveness.rs"]
mod liveness;
#[path = "../mic_choice.rs"]
mod mic_choice;
#[path = "../migrate.rs"]
mod migrate;
#[path = "../migrate_scale.rs"]
mod migrate_scale;
#[path = "../net_proxy.rs"]
mod net_proxy;
#[path = "../notes.rs"]
mod notes;
#[path = "../parallel.rs"]
mod parallel;
#[path = "../pol_host.rs"]
mod pol_host;
#[path = "../queue.rs"]
mod queue;
#[path = "../recording.rs"]
mod recording;
#[path = "../retain.rs"]
mod retain;
#[path = "../shelf.rs"]
mod shelf;
#[path = "../signal.rs"]
mod signal;
#[path = "../silence_gate.rs"]
mod silence_gate;
#[path = "../stats.rs"]
mod stats;
#[path = "../supervise.rs"]
mod supervise;
#[path = "../system_audio.rs"]
mod system_audio;
#[path = "../takes.rs"]
mod takes;
#[path = "../tape.rs"]
mod tape;
#[path = "../tape2.rs"]
mod tape2;
#[path = "../telemetry.rs"]
mod telemetry;
#[path = "../titles.rs"]
mod titles;
#[path = "../topic.rs"]
mod topic;
#[path = "../vad.rs"]
mod vad;
#[path = "../venue.rs"]
mod venue;
#[path = "../view.rs"]
mod view;
#[path = "../view_scale.rs"]
mod view_scale;
#[path = "../water.rs"]
mod water;
#[path = "../wav_bench.rs"]
mod wav_bench;
#[path = "../write.rs"]
mod write;
