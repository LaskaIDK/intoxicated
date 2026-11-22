# ADR-023: Audio is AAudio written straight to FreeBSD sound(4)

**Status:** accepted (2026-11-22). Replaces the earlier version of this ADR,
which kept PipeWire as the primary host backend with PulseAudio, ALSA and OSS
behind a `CORDIAL_AUDIO_HOST` seam.
**Related:** [ADR-024](ADR-024-x11-is-supported-again.md)

## Decision

The engine's audio goes out through **AAudio, implemented directly over
OSS** (`/dev/dsp*`). There is no sound server, no client library and no
build-time dependency in the path: `<sys/soundcard.h>` and the kernel's sound
driver are part of FreeBSD base.

- `native/oss_device.cpp` chooses the node, negotiates a stream on it and
  converts samples.
- `native/aaudio_oss.cpp` is the engine's `libaaudio.so`: the 26 AAudio names
  engine 2.748 resolves, with callback-driven playback on a writer thread of its
  own and blocking capture through `AAudioStream_read`.
- `native/fmod_java.cpp` answers `org.fmod.FMOD` (the gate) and
  `org.fmod.AudioDevice` (FMOD's Java fallback, on the same node).
- `native/opensl_refusal.cpp` supplies the eight OpenSL ES names
  `libroblox.so` links; `slCreateEngine` answers
  `SL_RESULT_FEATURE_UNSUPPORTED`.

The PipeWire, PulseAudio and ALSA backends, the OpenSL ES player and recorder,
and the `CORDIAL_AUDIO`, `CORDIAL_AUDIO_HOST` and `CORDIAL_AUDIO_DEVICE`
switches are gone.

## Why

On FreeBSD, OSS is the native layer and every other backend sits on top of it.
The old auto order (PipeWire, PulseAudio, ALSA, OSS) was written for Linux and
is upside down here. Measured on this machine on 2026-11-22:

- With PulseAudio running, game audio reached the headset with **300 to 335 ms**
  between the callback and the device (`pactl list sink-inputs`), because the
  stream had no buffer attributes and was resampled to the sink's 44.1 kHz.
- With PulseAudio down, auto selected ALSA, whose `oss` plugin refuses
  `FLOAT_LE`; the one output `openStream` failed, and because FMOD had already
  been told AAudio was available it gave up on audio for the process
  (`FMOD_RESULT:51` at `System::init` in 10 of 14 engine logs that day). No sound
  at all.
- A direct OSS stream on the same device negotiated at once (vchans make it
  non-exclusive) and held 8 to 10 ms of queued audio with 4 x 512 B fragments.

## How it behaves

**Device.** `INTOXICATED_AUDIO_DEVICE=/dev/dspN` when set, otherwise `/dev/dsp`,
which sound(4) aliases to `hw.snd.default_unit`. The startup line names the node
and its `/dev/sndstat` description. The node is fixed when a stream opens: a
later change of the default unit applies to the next stream, not a running one.

**Gate.** `org.fmod.FMOD.supportsAAudio()` answers from a real probe: open the
node non-blocking and negotiate the same format and fragments a stream will
use. The answer is cached for the process. Once FMOD has been told yes, a
refused output stream makes it abandon audio rather than fall back, so a false
yes is the one failure this design must not have. When the probe fails, FMOD
takes `org.fmod.AudioDevice`, which opens the same node as S16 at FMOD's own
channels and rate and blocks in `write` as its clock.

**Format.** The engine requests UNSPECIFIED and FMOD mixes float, so streams
report `PCM_FLOAT` and the writer converts to the device's mixing width
(`dev.pcm.N.play.vchanformat`, S16_LE on every unit here; S32_LE when that is
what the device mixes at). Channels and rate are requested as 2 and 48000 and
reported as whatever the kernel wrote back.

**Latency.** Four fragments of 128 frames (2.67 ms each at 48 kHz) by default.
The kernel rounds fragment counts up to a power of two, so the reachable totals
at 48 kHz S16 stereo are 10.7 ms and 21.3 ms; the smaller one is the default.
`getFramesPerBurst` is the fragment, and every data callback asks for exactly
that many frames. `INTOXICATED_AUDIO_FRAGMENT=COUNTxFRAMES` overrides the plan
for experiments, and `INTOXICATED_AUDIO_TRACE=1` logs callbacks, frames per
second, `GETODELAY` range, underruns, peak and the longest callback once a
second.

**Honest answers.** Underruns come from `SNDCTL_DSP_GETERROR` (accumulated,
since the kernel clears the counters on every read). A hard `write` error moves
the stream to DISCONNECTED and calls the error callback once from a thread of
its own. Refused with real AAudio codes: formats other than float, I16 and I32
(`ERROR_INVALID_FORMAT`), an INPUT stream with a data callback
(`ERROR_UNIMPLEMENTED`), `close` from the data callback
(`ERROR_INVALID_STATE`), and an output the node will not take
(`ERROR_UNAVAILABLE`).

**Microphone.** `openStream(INPUT)` opens nothing and answers its getters from
declared values (48000 Hz, 1 channel, PCM_I16, burst 480). `requestStart` opens
the node for reading; pause, stop and close each close it. FMOD opens an input
stream on every init and has never been seen starting it.

## Measured with the engine (2.748.0.1527, 2026-11-22)

A signed-in session in place 5938036553 for about 100 s, default settings,
`/dev/dsp` = pcm8 (JBL Quantum810 Wireless):

- `dlopen(libaaudio.so)` and 25 `dlsym`s, all resolved (FMOD did not look up
  `setInputPreset` on this run). No FMOD error in the engine log; `[FLog::Audio]
  InputDevice 0: Android audio output(...) 48000/1/4` present.
- Opens: OUTPUT probe without callbacks, OUTPUT with callbacks, OUTPUT with
  callbacks and capacity 8704 (the one that plays), INPUT never started.
- 375 callbacks per second of 128 frames, 47 994 frames per second per window
  (within 0.02% of 48 000), longest callback 2 to 14 us.
- `GETODELAY` 384 to 512 frames, 8.0 to 10.7 ms. Zero underruns
  (`SNDCTL_DSP_GETERROR`, and `sndctl -v` `xruns` for the client's vchan).
- With `INTOXICATED_AUDIO_DEVICE=/dev/dsp5` the same sequence ran on the Realtek
  rear output, with `sndctl -v -f /dev/dsp5` listing `cordial-run` on its vchan.

## What would change this

- A host where `/dev/dsp` cannot be opened alongside other clients (vchans off
  and the device busy). The probe then fails and FMOD uses `AudioDevice`, which
  will also fail; the honest outcome is silence with a startup line saying why.
- Underruns under a load this has not been run under. The fragment plan is one
  environment variable away from 4 x 256 (21.3 ms) and the trace shows it.
- A user who wants their PulseAudio routing honoured. Writing to the node
  bypasses the server; following a default sink live would need a client of it.
