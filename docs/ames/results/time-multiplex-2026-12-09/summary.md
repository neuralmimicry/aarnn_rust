# Faster than biological speed and time-multiplexing (SIMULATED)

Device: Anadigm/Okika AN231E04 on an Okika Pi.Ka (measured host path). Each kernel harness reruns unchanged on the time-scaled device for K = 1, 2, 4, ... (clocks K x faster, time constants K x shorter in real time). Verdicts are the harnesses' own (held-out, every device instance); every metric and verdict is PROPOSED. A design passing only the functional verdict is not biomimicry.

## Host paths

- **measured Pi.Ka path**: write latency 25 us, update frames of 53-107 us (the worst is used) and 885 frames/s sustained by a local client (MEASURED, crowpi2, 5 Dec 2026); jitter 20 us 1-sigma (ASSUMED); one SPI bus shared by a stack of 8 HATs (32 chips, UNVERIFIED stack); external 1 MS/s DAC and ADC with a 10 us read (ASSUMED: the Pi.Ka has no ADC path)
- **timed sequencer (ASSUMED)**: an FPGA or MCU per chip that clocks DAC writes, ADC reads and update frames itself: 1 us latency, 50 ns jitter, 5 us per parameter update (the datasheet's 'a few us', AN309), 1e5 frames/s, 1 MS/s converters (all ASSUMED)

## Acceleration per kernel

K max is the largest K (from 1, doubling, unbroken) at which an on-chip design meets the criterion on every held-out instance; the design is the harness's first passing one at K max. The binding factor comes from ablations at the next K: the factor that, kept at K max, alone restores the criterion.

| Kernel | Host path | K max, both verdicts | Design | What fails at the next K | Binding factor (ablation) |
|---|---|---|---|---|---|
| synaptic-filter | measured Pi.Ka path | 8 | step-locked/host-sum/16-bit/synced | K = 16: step-locked/host-sum/16-bit/synced: verdicts: functional 0/8, biological 0/8 | host latency and jitter |
| nmda-gate | measured Pi.Ka path | 8 | host-gate/16-bit/synced | K = 16: host-gate/16-bit/synced: verdicts: functional 0/8, biological 0/8 | no single factor |
| active-dendrite | measured Pi.Ka path | 512 | host-trigger/12-bit/synced/ca-input | K = 1024: host-trigger/12-bit/synced/ca-input: input DAC: 1024000 samples/s needed | not ablated |
| adaptive-threshold | measured Pi.Ka path | 8 | cascade/clamp/16-bit/synced | K = 16: cascade/clamp/16-bit/synced: verdicts: functional 1/8, biological 3/8 | host latency and jitter |
| stp | measured Pi.Ka path | 8 | split/u-on-chip/16-bit/synced | K = 16: split/u-on-chip/16-bit/synced: verdicts: functional 0/8, biological 5/8 | host latency and jitter |
| soma | measured Pi.Ka path | none | none | K = 1: lut-full/chip-reset: verdicts: functional 0/8, biological 0/8 | not ablated |
| synaptic-filter | timed sequencer (ASSUMED) | 128 | step-locked/analogue-sum/16-bit/synced | K = 256: step-locked/analogue-sum/16-bit/synced: verdicts: functional 0/8, biological 0/8 | no single factor |
| nmda-gate | timed sequencer (ASSUMED) | 64 | bio/host/16-bit/synced | K = 128: bio/host/16-bit/synced: functional only (biological 0/8) | clock lattice |
| active-dendrite | timed sequencer (ASSUMED) | 512 | host-trigger/12-bit | K = 1024: host-trigger/12-bit: input DAC: 1024000 samples/s needed | not ablated |
| adaptive-threshold | timed sequencer (ASSUMED) | 512 | split/clamp/16-bit/synced | K = 1024: split/clamp/16-bit/synced: input DAC: 1024000 samples/s needed | not ablated |
| stp | timed sequencer (ASSUMED) | 256 | host-jump/16-bit/synced | K = 512: host-jump/16-bit/synced: input DAC: 1024000 samples/s needed | not ablated |
| soma | timed sequencer (ASSUMED) | none | none | K = 1: lut-full/chip-reset: verdicts: functional 0/8, biological 0/8 | not ablated |

Each verdict alone (a design passing only the biological verdict follows the converged reference, not the engine; one passing only the functional verdict is not biomimicry):

| Kernel | Host path | K max, biological | Design | What fails at the next K | Binding factor (ablation) | K max, functional | Design | What fails at the next K |
|---|---|---|---|---|---|---|---|---|
| synaptic-filter | measured Pi.Ka path | 8 | step-locked/host-sum/16-bit/synced | K = 16: step-locked/host-sum/16-bit/synced: verdicts: functional 0/8, biological 0/8 | see both verdicts | 8 | step-locked/host-sum/12-bit/synced | K = 16: step-locked/host-sum/12-bit/synced: verdicts: functional 0/8, biological 0/8 |
| nmda-gate | measured Pi.Ka path | 8 | host-gate/16-bit/synced | K = 16: host-gate/16-bit/synced: verdicts: functional 0/8, biological 0/8 | see both verdicts | 8 | host-gate/16-bit/synced | K = 16: host-gate/16-bit/synced: verdicts: functional 0/8, biological 0/8 |
| active-dendrite | measured Pi.Ka path | 512 | host-trigger/12-bit/synced/ca-input | K = 1024: host-trigger/12-bit/synced/ca-input: input DAC: 1024000 samples/s needed | see both verdicts | 512 | host-trigger/12-bit/synced | K = 1024: host-trigger/12-bit/synced: input DAC: 1024000 samples/s needed |
| adaptive-threshold | measured Pi.Ka path | 8 | cascade/clamp/16-bit/synced | K = 16: cascade/clamp/16-bit/synced: verdicts: functional 1/8, biological 3/8 | see both verdicts | 8 | cascade/clamp/12-bit/synced | K = 16: cascade/clamp/12-bit/synced: verdicts: functional 2/8, biological 0/8 |
| stp | measured Pi.Ka path | 8 | host-jump/16-bit/synced/no-predict | K = 16: host-jump/16-bit/synced/no-predict: verdicts: functional 0/8, biological 0/8 | see both verdicts | 8 | split/u-on-chip/16-bit/synced | K = 16: split/u-on-chip/16-bit/synced: verdicts: functional 0/8, biological 5/8 |
| soma | measured Pi.Ka path | 4 | lut-split-pwl/chip-reset/timed-refractory/bio-tuned | K = 8: lut-split-pwl/chip-reset/timed-refractory/bio-tuned: verdicts: functional 0/8, biological 7/8 | leak or noise or host latency and jitter | 8 | lut-split-pwl/host-reset/engine-tuned | K = 16: lut-split-pwl/host-reset/engine-tuned: verdicts: functional 4/8, biological 0/8 |
| synaptic-filter | timed sequencer (ASSUMED) | 128 | step-locked/analogue-sum/16-bit/synced | K = 256: step-locked/analogue-sum/16-bit/synced: verdicts: functional 0/8, biological 0/8 | see both verdicts | 256 | step-locked/host-sum/12-bit | K = 512: step-locked/host-sum/12-bit: input DAC: 1536000 samples/s needed |
| nmda-gate | timed sequencer (ASSUMED) | 64 | bio/host/16-bit/synced | K = 128: bio/host/16-bit/synced: functional only (biological 0/8) | see both verdicts | 128 | bio/host/16-bit/synced | K = 256: bio/host/16-bit/synced: verdicts: functional 0/8, biological 0/8 |
| active-dendrite | timed sequencer (ASSUMED) | 512 | host-trigger/12-bit | K = 1024: host-trigger/12-bit: input DAC: 1024000 samples/s needed | see both verdicts | 512 | host-trigger/12-bit | K = 1024: host-trigger/12-bit: input DAC: 1024000 samples/s needed |
| adaptive-threshold | timed sequencer (ASSUMED) | 512 | split/clamp/16-bit/synced | K = 1024: split/clamp/16-bit/synced: input DAC: 1024000 samples/s needed | see both verdicts | 512 | split/clamp/16-bit/synced | K = 1024: split/clamp/16-bit/synced: input DAC: 1024000 samples/s needed |
| stp | timed sequencer (ASSUMED) | 512 | split/x-on-chip/16-bit/synced | K = 1024: split/x-on-chip/16-bit/synced: input DAC: 1024000 samples/s needed | see both verdicts | 256 | host-jump/16-bit/synced | K = 512: host-jump/16-bit/synced: input DAC: 1024000 samples/s needed |
| soma | timed sequencer (ASSUMED) | 8 | lut-split-pwl/chip-reset/timed-refractory/bio-tuned | K = 16: lut-split-pwl/chip-reset/timed-refractory/bio-tuned: verdicts: functional 0/8, biological 6/8 | clock lattice | 512 | lut-split-pwl/chip-reset/engine-tuned | K = 1024: lut-full/chip-reset: SAR conversion: 2000000 conversions/s needed, 1000000 ASSUMED |

Ablations (the ablated design at the next K, one factor kept at K max):

| Kernel | Host path | Criterion | Factor kept | Result |
|---|---|---|---|---|
| synaptic-filter | measured Pi.Ka path | both verdicts | clock lattice | verdicts: functional 0/8, biological 0/8 |
| synaptic-filter | measured Pi.Ka path | both verdicts | comparator | verdicts: functional 0/8, biological 0/8 |
| synaptic-filter | measured Pi.Ka path | both verdicts | leak | verdicts: functional 0/8, biological 0/8 |
| synaptic-filter | measured Pi.Ka path | both verdicts | noise | verdicts: functional 0/8, biological 0/8 |
| synaptic-filter | measured Pi.Ka path | both verdicts | host latency and jitter | both verdicts |
| nmda-gate | measured Pi.Ka path | both verdicts | clock lattice | verdicts: functional 0/8, biological 0/8 |
| nmda-gate | measured Pi.Ka path | both verdicts | comparator | verdicts: functional 0/8, biological 0/8 |
| nmda-gate | measured Pi.Ka path | both verdicts | leak | verdicts: functional 0/8, biological 0/8 |
| nmda-gate | measured Pi.Ka path | both verdicts | noise | verdicts: functional 0/8, biological 0/8 |
| nmda-gate | measured Pi.Ka path | both verdicts | host latency and jitter | functional only (biological 7/8) |
| adaptive-threshold | measured Pi.Ka path | both verdicts | clock lattice | verdicts: functional 1/8, biological 3/8 |
| adaptive-threshold | measured Pi.Ka path | both verdicts | comparator | verdicts: functional 1/8, biological 3/8 |
| adaptive-threshold | measured Pi.Ka path | both verdicts | leak | verdicts: functional 1/8, biological 3/8 |
| adaptive-threshold | measured Pi.Ka path | both verdicts | noise | verdicts: functional 1/8, biological 3/8 |
| adaptive-threshold | measured Pi.Ka path | both verdicts | host latency and jitter | both verdicts |
| stp | measured Pi.Ka path | both verdicts | clock lattice | verdicts: functional 0/8, biological 5/8 |
| stp | measured Pi.Ka path | both verdicts | comparator | verdicts: functional 0/8, biological 5/8 |
| stp | measured Pi.Ka path | both verdicts | leak | verdicts: functional 0/8, biological 5/8 |
| stp | measured Pi.Ka path | both verdicts | noise | verdicts: functional 0/8, biological 5/8 |
| stp | measured Pi.Ka path | both verdicts | host latency and jitter | both verdicts |
| soma | measured Pi.Ka path | biological verdict only | clock lattice | verdicts: functional 0/8, biological 7/8 |
| soma | measured Pi.Ka path | biological verdict only | comparator | verdicts: functional 0/8, biological 7/8 |
| soma | measured Pi.Ka path | biological verdict only | leak | biological only (functional 0/8) |
| soma | measured Pi.Ka path | biological verdict only | noise | biological only (functional 0/8) |
| soma | measured Pi.Ka path | biological verdict only | host latency and jitter | biological only (functional 0/8) |
| synaptic-filter | timed sequencer (ASSUMED) | both verdicts | clock lattice | functional only (biological 7/8) |
| synaptic-filter | timed sequencer (ASSUMED) | both verdicts | comparator | verdicts: functional 0/8, biological 0/8 |
| synaptic-filter | timed sequencer (ASSUMED) | both verdicts | leak | verdicts: functional 0/8, biological 0/8 |
| synaptic-filter | timed sequencer (ASSUMED) | both verdicts | noise | functional only (biological 5/8) |
| synaptic-filter | timed sequencer (ASSUMED) | both verdicts | host latency and jitter | functional only (biological 3/8) |
| nmda-gate | timed sequencer (ASSUMED) | both verdicts | clock lattice | both verdicts |
| nmda-gate | timed sequencer (ASSUMED) | both verdicts | comparator | functional only (biological 0/8) |
| nmda-gate | timed sequencer (ASSUMED) | both verdicts | leak | functional only (biological 0/8) |
| nmda-gate | timed sequencer (ASSUMED) | both verdicts | noise | functional only (biological 0/8) |
| nmda-gate | timed sequencer (ASSUMED) | both verdicts | host latency and jitter | functional only (biological 0/8) |
| soma | timed sequencer (ASSUMED) | biological verdict only | clock lattice | biological only (functional 0/8) |
| soma | timed sequencer (ASSUMED) | biological verdict only | comparator | verdicts: functional 0/8, biological 6/8 |
| soma | timed sequencer (ASSUMED) | biological verdict only | leak | verdicts: functional 0/8, biological 6/8 |
| soma | timed sequencer (ASSUMED) | biological verdict only | noise | verdicts: functional 0/8, biological 6/8 |
| soma | timed sequencer (ASSUMED) | biological verdict only | host latency and jitter | verdicts: functional 0/8, biological 6/8 |

## Multiplexing

Instances one chip serves with the best strategy per segment length, at the kernel's K max, for the design passing both verdicts, else the biological verdict alone, else (marked) the functional verdict alone. M counts only if swapping once per segment keeps the slowest state within the PROPOSED swap budget (1 % on its time constant, 1 % of full scale on its value); where the budget cuts M to 1, the M timing alone would allow is given. Segments longer than the loop delay break causality between neurons in the same batch (marked †).

**measured Pi.Ka path**

| Kernel | K | States | Slowest tau (ms) | Packed per chip | T_seg 1 ms | T_seg 2 ms | T_seg 5 ms | T_seg 10 ms | T_seg 20 ms | T_seg 50 ms | T_seg 100 ms |
|---|---|---|---|---|---|---|---|---|---|---|---|
| synaptic-filter | 8 | 3 | 100 | 1 | 1 (M 1) | 1 (M 1) | 1 (M 1) | 1 (M 1) | 1 (M 1) | 1 (M 1) | 2 (held sections, M 2) † |
| nmda-gate | 8 | 1 | 100 | 3 | 3 (M 1) | 3 (M 1) | 3 (M 1) | 3 (M 1) | 3 (M 1) | 3 (M 1) | 3 (M 1) |
| active-dendrite | 512 | 1 | 120 | 3 | 3 (M 1) | 3 (M 1) | 3 (M 1) | 3 (M 1) | 3 (M 1) | 3 (M 1) | 3 (M 1) |
| adaptive-threshold | 8 | 2 | 2000 | 1 | 1 (M 1) | 1 (M 1) | 1 (M 1) | 1 (M 1) | 1 (M 1) | 1 (M 1) | 1 (M 1; timing alone M 2) |
| stp | 8 | 1 | 200 | 3 | 3 (M 1) | 3 (M 1) | 3 (M 1) | 3 (M 1) | 3 (M 1) | 3 (M 1) | 3 (M 1) |
| soma (biological verdict only) | 4 | 2 | 49.99 | 1 | 1 (M 1) | 1 (M 1) | 1 (M 1) | 1 (M 1) | 1 (M 1) | 1 (M 1) | 1 (M 1) |

**timed sequencer (ASSUMED)**

| Kernel | K | States | Slowest tau (ms) | Packed per chip | T_seg 1 ms | T_seg 2 ms | T_seg 5 ms | T_seg 10 ms | T_seg 20 ms | T_seg 50 ms | T_seg 100 ms |
|---|---|---|---|---|---|---|---|---|---|---|---|
| synaptic-filter | 128 | 3 | 100 | 1 | 1 (M 1; timing alone M 16) | 33 (drive to state, M 33) † | 61 (drive to state, M 61) † | 83 (drive to state, M 83) † | 100 (drive to state, M 100) † | 115 (drive to state, M 115) † | 121 (drive to state, M 121) † |
| nmda-gate | 64 | 1 | 100 | 3 | 3 (M 1; timing alone M 16) | 81 (drive to state, M 27) † | 123 (drive to state, M 41) † | 150 (drive to state, M 50) † | 168 (drive to state, M 56) † | 180 (drive to state, M 60) † | 186 (drive to state, M 62) † |
| active-dendrite | 512 | 1 | 120 | 3 | 3 (M 1; timing alone M 16) | 99 (drive to state, M 33) † | 249 (drive to state, M 83) † | 486 (drive to state, M 162) † | 738 (drive to state, M 246) † | 1074 (drive to state, M 358) † | 1263 (drive to state, M 421) † |
| adaptive-threshold | 512 | 1 | 200 | 3 | 3 (M 1; timing alone M 16) | 3 (M 1; timing alone M 33) | 249 (drive to state, M 83) † | 486 (drive to state, M 162) † | 738 (drive to state, M 246) † | 1074 (drive to state, M 358) † | 1263 (drive to state, M 421) † |
| stp | 256 | 2 | 800 | 1 | 1 (M 1; timing alone M 25) | 1 (M 1; timing alone M 50) | 1 (M 1; timing alone M 105) | 149 (drive to state, M 149) † | 188 (drive to state, M 188) † | 223 (drive to state, M 223) † | 238 (drive to state, M 238) † |
| soma (biological verdict only) | 8 | 2 | 50 | 1 | 6 (drive to state, M 6) | 7 (drive to state, M 7) † | 7 (drive to state, M 7) † | 7 (drive to state, M 7) † | 7 (drive to state, M 7) † | 7 (drive to state, M 7) † | 7 (drive to state, M 7) † |

Per strategy at T_seg = 1 ms and 10 ms: M (M from timing alone; swap time; swap error on the time constant and on the state; what bounds M):

| Kernel | Host path | T_seg (ms) | Drive to state | Reset and re-integrate | Held sections |
|---|---|---|---|---|---|
| synaptic-filter | measured Pi.Ka path | 1 | 1 (1; 681 us; 1.01 %, 0.26 %; update frames: 0.03 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 7.8e4 us; 1.01 %, 0.26 %; update frames: 0.03 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 107 us; 24.97 %, 4.65 %; update frames: 0.03 per chip per segment (885/s on a bus of 32 chips)) |
| synaptic-filter | measured Pi.Ka path | 10 | 1 (1; 681 us; 0.10 %, 0.05 %; update frames: 0.28 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 7.8e4 us; 0.10 %, 0.05 %; update frames: 0.28 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 107 us; 2.04 %, 0.47 %; update frames: 0.28 per chip per segment (885/s on a bus of 32 chips)) |
| nmda-gate | measured Pi.Ka path | 1 | 1 (1; 227 us; 1.01 %, 0.26 %; update frames: 0.03 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 7.8e4 us; 1.01 %, 0.26 %; update frames: 0.03 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 107 us; 24.97 %, 4.65 %; update frames: 0.03 per chip per segment (885/s on a bus of 32 chips)) |
| nmda-gate | measured Pi.Ka path | 10 | 1 (1; 227 us; 0.10 %, 0.05 %; update frames: 0.28 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 7.8e4 us; 0.10 %, 0.05 %; update frames: 0.28 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 107 us; 2.04 %, 0.47 %; update frames: 0.28 per chip per segment (885/s on a bus of 32 chips)) |
| active-dendrite | measured Pi.Ka path | 1 | 1 (1; 227 us; 1.21 %, 0.30 %; update frames: 0.03 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 1579.11 us; 1.21 %, 0.30 %; update frames: 0.03 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 107 us; 31.54 %, 5.83 %; update frames: 0.03 per chip per segment (885/s on a bus of 32 chips)) |
| active-dendrite | measured Pi.Ka path | 10 | 1 (1; 227 us; 0.12 %, 0.06 %; update frames: 0.28 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 1579.11 us; 0.12 %, 0.06 %; update frames: 0.28 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 107 us; 2.46 %, 0.55 %; update frames: 0.28 per chip per segment (885/s on a bus of 32 chips)) |
| adaptive-threshold | measured Pi.Ka path | 1 | 1 (1; 454 us; 25.00 %, 4.33 %; update frames: 0.03 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 1.6e6 us; 25.00 %, 4.33 %; update frames: 0.03 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 107 us; unbounded, unbounded; update frames: 0.03 per chip per segment (885/s on a bus of 32 chips)) |
| adaptive-threshold | measured Pi.Ka path | 10 | 1 (1; 454 us; 2.04 %, 0.46 %; update frames: 0.28 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 1.6e6 us; 2.04 %, 0.46 %; update frames: 0.28 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 107 us; 66.56 %, 12.04 %; update frames: 0.28 per chip per segment (885/s on a bus of 32 chips)) |
| stp | measured Pi.Ka path | 1 | 1 (1; 227 us; 2.04 %, 0.46 %; update frames: 0.03 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 1.6e5 us; 2.04 %, 0.46 %; update frames: 0.03 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 107 us; 66.56 %, 12.04 %; update frames: 0.03 per chip per segment (885/s on a bus of 32 chips)) |
| stp | measured Pi.Ka path | 10 | 1 (1; 227 us; 0.20 %, 0.08 %; update frames: 0.28 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 1.6e5 us; 0.20 %, 0.08 %; update frames: 0.28 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 107 us; 4.16 %, 0.87 %; update frames: 0.28 per chip per segment (885/s on a bus of 32 chips)) |
| soma | measured Pi.Ka path | 1 | 1 (1; 454 us; 0.50 %, 0.15 %; update frames: 0.03 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 7.8e4 us; 0.50 %, 0.15 %; update frames: 0.03 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 107 us; 11.10 %, 2.15 %; update frames: 0.03 per chip per segment (885/s on a bus of 32 chips)) |
| soma | measured Pi.Ka path | 10 | 1 (1; 454 us; 0.05 %, 0.03 %; update frames: 0.28 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 7.8e4 us; 0.05 %, 0.03 %; update frames: 0.28 per chip per segment (885/s on a bus of 32 chips)) | 1 (1; 107 us; 1.01 %, 0.26 %; update frames: 0.28 per chip per segment (885/s on a bus of 32 chips)) |
| synaptic-filter | timed sequencer (ASSUMED) | 1 | 1 (16; 42 us; 1.01 %, 0.26 %; swap error: tau 1.01 %, state 0.26 % of full scale per 1 ms segment (timing alone allows M 16)) | 1 (1; 4891.69 us; 1.01 %, 0.26 %; time: bursts plus swaps fill the segment) | 1 (2; 5 us; 24.97 %, 4.65 %; swap error: tau 24.97 %, state 4.65 % of full scale per 1 ms segment (timing alone allows M 2)) |
| synaptic-filter | timed sequencer (ASSUMED) | 10 | 83 (83; 42 us; 0.10 %, 0.05 %; time: bursts plus swaps fill the segment) | 2 (2; 4891.69 us; 0.10 %, 0.05 %; time: bursts plus swaps fill the segment) | 1 (2; 5 us; 2.04 %, 0.47 %; swap error: tau 2.04 %, state 0.47 % of full scale per 10 ms segment (timing alone allows M 2)) |
| nmda-gate | timed sequencer (ASSUMED) | 1 | 1 (16; 14 us; 1.01 %, 0.26 %; swap error: tau 1.01 %, state 0.26 % of full scale per 1 ms segment (timing alone allows M 16)) | 1 (1; 9753.38 us; 1.01 %, 0.26 %; time: bursts plus swaps fill the segment) | 1 (2; 5 us; 24.97 %, 4.65 %; swap error: tau 24.97 %, state 4.65 % of full scale per 1 ms segment (timing alone allows M 2)) |
| nmda-gate | timed sequencer (ASSUMED) | 10 | 50 (50; 14 us; 0.10 %, 0.05 %; time: bursts plus swaps fill the segment) | 1 (1; 9753.38 us; 0.10 %, 0.05 %; time: bursts plus swaps fill the segment) | 1 (2; 5 us; 2.04 %, 0.47 %; swap error: tau 2.04 %, state 0.47 % of full scale per 10 ms segment (timing alone allows M 2)) |
| active-dendrite | timed sequencer (ASSUMED) | 1 | 1 (16; 14 us; 1.21 %, 0.30 %; swap error: tau 1.21 %, state 0.30 % of full scale per 1 ms segment (timing alone allows M 16)) | 1 (1; 1468.11 us; 1.21 %, 0.30 %; time: bursts plus swaps fill the segment) | 1 (2; 5 us; 31.54 %, 5.83 %; swap error: tau 31.54 %, state 5.83 % of full scale per 1 ms segment (timing alone allows M 2)) |
| active-dendrite | timed sequencer (ASSUMED) | 10 | 162 (162; 14 us; 0.12 %, 0.06 %; time: bursts plus swaps fill the segment) | 2 (2; 1468.11 us; 0.12 %, 0.06 %; time: bursts plus swaps fill the segment) | 1 (2; 5 us; 2.46 %, 0.55 %; swap error: tau 2.46 %, state 0.55 % of full scale per 10 ms segment (timing alone allows M 2)) |
| adaptive-threshold | timed sequencer (ASSUMED) | 1 | 1 (16; 14 us; 2.04 %, 0.46 %; swap error: tau 2.04 %, state 0.46 % of full scale per 1 ms segment (timing alone allows M 16)) | 1 (1; 2442.85 us; 2.04 %, 0.46 %; time: bursts plus swaps fill the segment) | 1 (2; 5 us; 66.56 %, 12.04 %; swap error: tau 66.56 %, state 12.04 % of full scale per 1 ms segment (timing alone allows M 2)) |
| adaptive-threshold | timed sequencer (ASSUMED) | 10 | 162 (162; 14 us; 0.20 %, 0.08 %; time: bursts plus swaps fill the segment) | 1 (1; 2442.85 us; 0.20 %, 0.08 %; time: bursts plus swaps fill the segment) | 1 (2; 5 us; 4.16 %, 0.87 %; swap error: tau 4.16 %, state 0.87 % of full scale per 10 ms segment (timing alone allows M 2)) |
| stp | timed sequencer (ASSUMED) | 1 | 1 (25; 28 us; 8.70 %, 1.63 %; swap error: tau 8.70 %, state 1.63 % of full scale per 1 ms segment (timing alone allows M 25)) | 1 (1; 2.0e4 us; 8.70 %, 1.63 %; time: bursts plus swaps fill the segment) | 1 (4; 5 us; unbounded, unbounded; swap error: tau inf %, state inf % of full scale per 1 ms segment (timing alone allows M 4)) |
| stp | timed sequencer (ASSUMED) | 10 | 149 (149; 28 us; 0.81 %, 0.22 %; time: bursts plus swaps fill the segment) | 1 (1; 2.0e4 us; 0.81 %, 0.22 %; time: bursts plus swaps fill the segment) | 1 (4; 5 us; 19.02 %, 3.59 %; swap error: tau 19.02 %, state 3.59 % of full scale per 10 ms segment (timing alone allows M 4)) |
| soma | timed sequencer (ASSUMED) | 1 | 6 (6; 28 us; 0.50 %, 0.15 %; time: bursts plus swaps fill the segment) | 1 (1; 3.9e4 us; 0.50 %, 0.15 %; time: bursts plus swaps fill the segment) | 1 (1; 5 us; 11.10 %, 2.15 %; spare op-amps hold 0 waiting instance(s)) |
| soma | timed sequencer (ASSUMED) | 10 | 7 (7; 28 us; 0.05 %, 0.03 %; time: bursts plus swaps fill the segment) | 1 (1; 3.9e4 us; 0.05 %, 0.03 %; time: bursts plus swaps fill the segment) | 1 (1; 5 us; 1.01 %, 0.26 %; spare op-amps hold 0 waiting instance(s)) |

Round-trip gain error a swap may leave and still keep the slowest state's time constant within 1 % (about budget x T_seg / tau), against 1e-4 assumed for a host-calibrated chain and 2 x 0.1 % for held sections:

| Kernel | Slowest tau (ms) | T_seg 1 ms | T_seg 10 ms |
|---|---|---|---|
| synaptic-filter | 100 | 9.9e-5 | 9.9e-4 |
| nmda-gate | 100 | 9.9e-5 | 9.9e-4 |
| active-dendrite | 120 | 8.3e-5 | 8.3e-4 |
| adaptive-threshold | 2000 | 5.0e-6 | 5.0e-5 |
| stp | 200 | 5.0e-5 | 5.0e-4 |
| soma | 49.99 | 2.0e-4 | 2.0e-3 |

A stateless stage (the LUT, a Multiplier or a comparator with no state behind it) has nothing to swap; one serves many instances per step, at the cost of one input write and one output read each:

| Host path | Evaluations per stage per 1 ms step | Bound |
|---|---|---|
| measured Pi.Ka path | 100 | the output read |
| timed sequencer (ASSUMED) | 1000 | the SAR (ASSUMED 1 MS/s) |

## Scale-up to 86.1e9 neurons

One instance of each on-chip kernel per neuron, with designs passing both verdicts, else the biological verdict alone (marked); a kernel with neither stays on the host. Chips with one instance per chip (the baseline), by packing alone, and with the kernel's K max and the best multiplexing strategy at the segment length shown. Every chip and power figure scales with the neuron count: +- 9.4 % (+- 8.1e9, Azevedo et al. 2009).

| Host path | T_seg (ms) | Kernel | Design | Packed per chip | K | M (strategy) | Per chip | Chips, 1 per instance | Chips, packing | Chips, K and M | Power (W), 1 per instance | Power (W), packing | Power (W), K and M | Converter samples/s |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| measured Pi.Ka path | 1 | synaptic-filter | step-locked/host-sum/16-bit/synced | 1 | 8 | 1 | 1 | 8.6e10 | 8.6e10 | 8.6e10 | 5.7e9 | 5.7e9 | 5.7e9 | 5.2e14 |
| measured Pi.Ka path | 1 | nmda-gate | host-gate/16-bit/synced | 3 | 8 | 1 | 3 | 8.6e10 | 2.9e10 | 2.9e10 | 2.8e9 | 1.9e9 | 1.9e9 | 1.7e14 |
| measured Pi.Ka path | 1 | active-dendrite | host-trigger/12-bit/synced/ca-input | 3 | 512 | 1 | 3 | 8.6e10 | 2.9e10 | 2.9e10 | 2.8e9 | 1.9e9 | 1.9e9 | 1.7e14 |
| measured Pi.Ka path | 1 | adaptive-threshold | cascade/clamp/16-bit/synced | 1 | 8 | 1 | 1 | 8.6e10 | 8.6e10 | 8.6e10 | 4.3e9 | 4.3e9 | 4.3e9 | 3.4e14 |
| measured Pi.Ka path | 1 | stp | split/u-on-chip/16-bit/synced | 3 | 8 | 1 | 3 | 8.6e10 | 2.9e10 | 2.9e10 | 2.8e9 | 1.9e9 | 1.9e9 | 1.7e14 |
| measured Pi.Ka path | 1 | soma | lut-split-pwl/chip-reset/timed-refractory/bio-tuned (biological verdict only) | 1 | 4 | 1 | 1 | 8.6e10 | 8.6e10 | 8.6e10 | 1.2e10 | 1.2e10 | 1.2e10 | 1.7e14 |
| measured Pi.Ka path | 1 | **all on-chip kernels** | | | | | | 5.2e11 | 3.4e11 | 3.4e11 | 3.0e10 | 2.7e10 | 2.7e10 | 1.5e15 |
| measured Pi.Ka path | 10 | synaptic-filter | step-locked/host-sum/16-bit/synced | 1 | 8 | 1 | 1 | 8.6e10 | 8.6e10 | 8.6e10 | 5.7e9 | 5.7e9 | 5.7e9 | 5.2e14 |
| measured Pi.Ka path | 10 | nmda-gate | host-gate/16-bit/synced | 3 | 8 | 1 | 3 | 8.6e10 | 2.9e10 | 2.9e10 | 2.8e9 | 1.9e9 | 1.9e9 | 1.7e14 |
| measured Pi.Ka path | 10 | active-dendrite | host-trigger/12-bit/synced/ca-input | 3 | 512 | 1 | 3 | 8.6e10 | 2.9e10 | 2.9e10 | 2.8e9 | 1.9e9 | 1.9e9 | 1.7e14 |
| measured Pi.Ka path | 10 | adaptive-threshold | cascade/clamp/16-bit/synced | 1 | 8 | 1 | 1 | 8.6e10 | 8.6e10 | 8.6e10 | 4.3e9 | 4.3e9 | 4.3e9 | 3.4e14 |
| measured Pi.Ka path | 10 | stp | split/u-on-chip/16-bit/synced | 3 | 8 | 1 | 3 | 8.6e10 | 2.9e10 | 2.9e10 | 2.8e9 | 1.9e9 | 1.9e9 | 1.7e14 |
| measured Pi.Ka path | 10 | soma | lut-split-pwl/chip-reset/timed-refractory/bio-tuned (biological verdict only) | 1 | 4 | 1 | 1 | 8.6e10 | 8.6e10 | 8.6e10 | 1.2e10 | 1.2e10 | 1.2e10 | 1.7e14 |
| measured Pi.Ka path | 10 | **all on-chip kernels** | | | | | | 5.2e11 | 3.4e11 | 3.4e11 | 3.0e10 | 2.7e10 | 2.7e10 | 1.5e15 |
| timed sequencer (ASSUMED) | 1 | synaptic-filter | step-locked/analogue-sum/16-bit/synced | 1 | 128 | 1 | 1 | 8.6e10 | 8.6e10 | 8.6e10 | 7.2e9 | 7.2e9 | 7.2e9 | 3.4e14 |
| timed sequencer (ASSUMED) | 1 | nmda-gate | bio/host/16-bit/synced | 3 | 64 | 1 | 3 | 8.6e10 | 2.9e10 | 2.9e10 | 2.8e9 | 1.9e9 | 1.9e9 | 1.7e14 |
| timed sequencer (ASSUMED) | 1 | active-dendrite | host-trigger/12-bit | 3 | 512 | 1 | 3 | 8.6e10 | 2.9e10 | 2.9e10 | 2.8e9 | 1.9e9 | 1.9e9 | 1.7e14 |
| timed sequencer (ASSUMED) | 1 | adaptive-threshold | split/clamp/16-bit/synced | 3 | 512 | 1 | 3 | 8.6e10 | 2.9e10 | 2.9e10 | 2.8e9 | 1.9e9 | 1.9e9 | 1.7e14 |
| timed sequencer (ASSUMED) | 1 | stp | host-jump/16-bit/synced | 1 | 256 | 1 | 1 | 8.6e10 | 8.6e10 | 8.6e10 | 4.3e9 | 4.3e9 | 4.3e9 | 3.4e14 |
| timed sequencer (ASSUMED) | 1 | soma | lut-split-pwl/chip-reset/timed-refractory/bio-tuned (biological verdict only) | 1 | 8 | 6 (drive to state) | 6 | 8.6e10 | 8.6e10 | 1.4e10 | 1.2e10 | 1.2e10 | 1.9e9 | 1.7e14 |
| timed sequencer (ASSUMED) | 1 | **all on-chip kernels** | | | | | | 5.2e11 | 3.4e11 | 2.7e11 | 3.1e10 | 2.9e10 | 1.9e10 | 1.4e15 |
| timed sequencer (ASSUMED) | 10 | synaptic-filter | step-locked/analogue-sum/16-bit/synced | 1 | 128 | 83 (drive to state) | 83 | 8.6e10 | 8.6e10 | 1.0e9 | 7.2e9 | 7.2e9 | 8.7e7 | 3.4e14 |
| timed sequencer (ASSUMED) | 10 | nmda-gate | bio/host/16-bit/synced | 3 | 64 | 50 (drive to state) | 150 | 8.6e10 | 2.9e10 | 5.7e8 | 2.8e9 | 1.9e9 | 3.8e7 | 1.7e14 |
| timed sequencer (ASSUMED) | 10 | active-dendrite | host-trigger/12-bit | 3 | 512 | 162 (drive to state) | 486 | 8.6e10 | 2.9e10 | 1.8e8 | 2.8e9 | 1.9e9 | 1.2e7 | 1.7e14 |
| timed sequencer (ASSUMED) | 10 | adaptive-threshold | split/clamp/16-bit/synced | 3 | 512 | 162 (drive to state) | 486 | 8.6e10 | 2.9e10 | 1.8e8 | 2.8e9 | 1.9e9 | 1.2e7 | 1.7e14 |
| timed sequencer (ASSUMED) | 10 | stp | host-jump/16-bit/synced | 1 | 256 | 149 (drive to state) | 149 | 8.6e10 | 8.6e10 | 5.8e8 | 4.3e9 | 4.3e9 | 2.9e7 | 3.4e14 |
| timed sequencer (ASSUMED) | 10 | soma | lut-split-pwl/chip-reset/timed-refractory/bio-tuned (biological verdict only) | 1 | 8 | 7 (drive to state) | 7 | 8.6e10 | 8.6e10 | 1.2e10 | 1.2e10 | 1.2e10 | 1.7e9 | 1.7e14 |
| timed sequencer (ASSUMED) | 10 | **all on-chip kernels** | | | | | | 5.2e11 | 3.4e11 | 1.5e10 | 3.1e10 | 2.9e10 | 1.8e9 | 1.4e15 |

| Host path | T_seg (ms) | Chips, 1 per instance | Chips, packing | Chips, K and M | Pi.Ka HATs | Stacked Pis | Cost (US$, HATs) | Power (W) | Converters at 1 MS/s | Neurons per Pi.Ka | Neurons per stacked Pi | Kernels on the host |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| measured Pi.Ka path | 1 | 5.2e11 | 3.4e11 | 3.4e11 | 8.6e10 | 1.1e10 | 1.3e13 | 2.7e10 | 1.5e9 | 1 | 8 | none |
| measured Pi.Ka path | 10 | 5.2e11 | 3.4e11 | 3.4e11 | 8.6e10 | 1.1e10 | 1.3e13 | 2.7e10 | 1.5e9 | 1 | 8 | none |
| timed sequencer (ASSUMED) | 1 | 5.2e11 | 3.4e11 | 2.7e11 | 6.8e10 | 8.5e9 | 1.1e13 | 1.9e10 | 1.4e9 | 1 | 10 | none |
| timed sequencer (ASSUMED) | 10 | 5.2e11 | 3.4e11 | 1.5e10 | 3.7e9 | 4.6e8 | 5.8e11 | 1.8e9 | 1.4e9 | 23 | 185 | none |

Short-term plasticity per synapse (biology keeps a release state per terminal; the engine keeps one per presynaptic neuron):

| Host path | T_seg (ms) | Synapses | Chips, packing | Chips, K and M |
|---|---|---|---|---|
| measured Pi.Ka path | 1 | 1.0e14 | 3.3e13 | 3.3e13 |
| measured Pi.Ka path | 1 | 1.0e15 | 3.3e14 | 3.3e14 |
| measured Pi.Ka path | 10 | 1.0e14 | 3.3e13 | 3.3e13 |
| measured Pi.Ka path | 10 | 1.0e15 | 3.3e14 | 3.3e14 |
| timed sequencer (ASSUMED) | 1 | 1.0e14 | 1.0e14 | 1.0e14 |
| timed sequencer (ASSUMED) | 1 | 1.0e15 | 1.0e15 | 1.0e15 |
| timed sequencer (ASSUMED) | 10 | 1.0e14 | 1.0e14 | 6.7e11 |
| timed sequencer (ASSUMED) | 10 | 1.0e15 | 1.0e15 | 6.7e12 |

Synaptic events the hosts must add up (digital; neither K nor M touches them):

| Synapses | Mean rate (Hz) | Events/s |
|---|---|---|
| 1.0e14 | 0.1 | 1.0e13 |
| 1.0e14 | 1 | 1.0e14 |
| 1.0e14 | 10 | 1.0e15 |
| 1.0e15 | 0.1 | 1.0e14 |
| 1.0e15 | 1 | 1.0e15 |
| 1.0e15 | 10 | 1.0e16 |

## Assumptions

- time-scaling equivalence: a K x faster run equals the biological-speed run on a device with frequency limits and the 16 MHz lattice divided by K, leak divided by K, noise density times sqrt(K), and comparator delay, host latency and jitter times K
- binding factors: at the first K the biological design fails, the harness reruns with one factor at a time kept at the last passing K; a factor binds if that alone restores both verdicts on every instance
- 8-bit SAR conversion at most 1000000 per second (ASSUMED)
- op-amp settling within a tick at any clock up to the device's CAB maximum (4 MHz for most CAMs, datasheet)
- state save needs an output cell and an external ADC per chip (the Pi.Ka exposes each chip to the Pi only through two digital lines); restore needs a tracking configuration of each section, and held sections need switched routing between op-amps (neither decoded)
- swap errors (ASSUMED): drive to state and reset-and-re-integrate pass each state through 16-bit ADC and DAC, with the chain's gain calibrated by the host to 1e-4 and its offset to half an LSB, plus the read's noise over the ADC's band; held sections take two capacitor transfers per swap, each with 0.1 % ratio mismatch and a 250 uV auto-nulled offset the host cannot reach, uncorrected
- swap budget (PROPOSED): at most 1 % error on the slowest state's effective time constant and 1 % of full scale on its value, one fifth of the harnesses' 5 % tolerances; the harness verdicts were not rerun with swap errors injected, so M > 1 is an estimate, not a verdict
- reset-and-re-integrate waits 6.24 time constants (settled to half an 8-bit LSB)
- swaps on one chip run in series (one ADC, one bus); bursts of the chip's packed instances run in parallel
- power: 3.3 V x (4.6 mA + 5.2 mA per op-amp in use), capped at 0.25 W per chip (datasheet fit), independent of the clock (op-amp bias dominates, ASSUMED)
- Pi.Ka: 4 chips per HAT (VERIFIED), 8 HATs per Pi (UNVERIFIED), US$156 per HAT (SECONDARY)
- neurons: 86.1e9 +- 8.1e9 (Azevedo et al. 2009); synapses 1e14-1e15 (ASSUMED range)
- one instance of each kernel per neuron, as the engine keeps them (synaptic filter per neuron site, STP per presynaptic neuron); synapses are weights summed by the host; STP per synapse shown separately
- temporal batching keeps causality only if a segment is no longer than the shortest delay between neurons that talk within it (1 ms: the engine's step)
