# Freenove Big Hexapod: supervised bring-up

This runbook connects the owner's real Freenove Big Hexapod Robot Kit for
Raspberry Pi (FNK0052, Raspberry Pi 4) to an AARNN brain through
`crates/aarnn-body-freenove` (`aarnn-freenove`). The robot presents the
twin's body record (`sim/content/embodiments/generated/hexapod.json`)
unchanged: the same model and IO digests, the same 38 sensory and 18 motor
names, and the same AER1 reference transport as the MuJoCo and Webots
adapters. A network built for the twin binds to the robot without change.

Physical actuation is risk class R5. **Nobody has run this code on the
robot yet.** Every step below was tested against a register-level simulation
of the robot's chips and the twin, not against hardware. The first live
session is supervised by the owner, in person, in the order given here, and
stops at the first surprise.

## Safety model in one page

- **Starts disarmed.** Every session starts with every servo output off
  (PCA9685 full-off), whatever the stock software left driving.
- **Arming is local and deliberate** (owner decision D2). `aarnn-freenove
  arm` refuses to run without an interactive terminal on the robot, and the
  person must type the mode's phrase (`ARM STAND` or `ARM FLOOR`). The only
  control path is a Unix socket in a 0700 directory on the Pi that accepts
  only the same user. There is no network control endpoint and no remote or
  authenticated arm path in the code (`control::REMOTE_ARM = false`); the
  engine link carries sensor and motor spikes only.
- **Arming is gated**: a live brain link, a fresh IMU reading with the body
  level, both batteries at 7.0 V or more, no latched watchdog or fault, a
  live guard process, and a **presence code** in either mode: the robot
  beeps a one-time 6-digit code (each digit 1 to 5 beeps, a pause between
  digits, the whole code twice; up to about 37 s). It is never sent over
  the control socket, printed on stdout or stderr, or written to the
  journal; with `--presence-console /dev/tty1` it is also shown on a screen
  attached to the robot. `arm` asks for it. With an e-stop button fitted,
  the button must also be pressed and released while the code is open. A
  code is valid 90 s, for one attempt in the mode it was asked for; a new
  one can be asked for every 10 s. **Three wrong codes lock arming out for
  10 minutes** (the buzzer sounds for 2 s; every wrong code is logged). The
  lockout survives a restart of the bridge (`presence-lockout.json` in the
  state directory); a press and release of the e-stop button, if fitted,
  ends it early. Floor mode also needs a verified calibration and a clean
  stand-mode session (see "Safety settings" below).
- **Arming is gradual**: 1.5 s of beeps, then the legs energise one at a
  time into a low crouch, then the network's targets blend in over 3 s.
- **Every command is shaped** before it reaches a servo: clamped to the
  calibrated per-joint limits, then velocity and acceleration limited
  (stand mode 120 deg/s, floor mode 240 deg/s), independent of the network
  and the link. Then three independent range checks: the bridge stops the
  robot (`out_of_range`) if a command is outside its joint's limits or its
  pulse outside the calibration's 0..180 deg pulses; the calibration itself
  is refused unless every joint limit, with its offset, lies inside the
  servo's 0..180 deg; and the PCA9685 driver clamps every pulse to the
  map's 500..2500 us whatever asks for it (the bridge, `calibrate jog`),
  then clamps the register count itself, after the oscillator scaling, to
  the counts 500..2500 us take at the programmed period. The calibration
  only accepts a 40..60 Hz PWM rate and an oscillator of 25 MHz +- 8 %
  (23..27 MHz), so a mistyped value cannot stretch a pulse by more than the
  oscillator's own tolerance. That tolerance is the residual: until the
  real PWM rate is measured (step 5, "pwm"), a chip whose oscillator is
  8 % slower than the calibration says turns a pulse commanded as 2500 us
  into about 2700 us.
- **Safety settings.** Every field of the safety settings is bounded. An
  accepted stand session records the settings it ran under and their
  digest. Floor mode then needs settings no looser than that session's for
  everything the stand exercised; the floor-only settings (floor tilt limit,
  floor and sit motion limits, which stops sit and for how long) were never
  exercised on the stand, so they must be no looser than the reviewed
  defaults (and `sit_s`, `sit_on` equal to them).
- **Automatic stops** (all tested, see "Tests" below):

  | Trigger | Default | Action |
  |---|---|---|
  | Operator (`estop`, Enter in the run console) | at once | relax |
  | Process stop (Ctrl-C, SIGTERM, SIGHUP, SIGQUIT) | at once | relax, exit |
  | Ctrl-Z (SIGTSTP) | at once | relax, keep running (never suspends) |
  | Process stopped (SIGSTOP, a debugger) | ~0.3 s without a heartbeat | the guard kills it and relaxes |
  | Control loop wedged, the rest of the process running | 0.2 s: the hardware thread's watchdog; ~0.85 s: the guard (0.5 s without progress, then 0.3 s without a heartbeat) | relax every servo; then the guard kills the process and relaxes again |
  | The guard process dies | at once | relax; arming refused until restart |
  | The guard stopped or wedged (echoes no heartbeat) | 0.5 s | relax; arming refused until restart |
  | E-stop button (optional GPIO, normally closed, off by default) | pressed or wire cut | relax |
  | Brain link silent (dead-man) | 200 ms | floor: sit, then relax; stand: relax |
  | Brain link fault (closed, wrong width) | at once | as above |
  | Battery low (servo or Pi pack) | < 6.4 V for 1 s | as above |
  | Battery reading stale | 3 s | as above |
  | Command out of range | > limit + 10 deg for 40 ms | as above |
  | Non-finite command | at once | as above |
  | Tilt | stand 12 deg, floor 35 deg | relax |
  | Free fall | < 0.35 g for 60 ms | relax |
  | IMU stale or unreadable | 200 ms | relax |
  | IMU frozen (identical samples) | 200 ms | relax |
  | IMU fell asleep (PWR_MGMT_1 SLEEP) | checked every 0.5 s | relax |
  | Control loop late | 200 ms | relax |
  | Hardware thread: control loop silent | 200 ms | relax every servo itself, latch |
  | Servo bus fault (whole or part of a write NACKed) | at once | relax, latch |
  | A chip does not acknowledge its relax | at once | retry every 20 ms until confirmed; no reset meanwhile |
  | Hardware thread panics | at once | relax, latch, process exits, the guard relaxes again |
  | Hardware thread hangs in a bus call | 400 ms | process exits, the guard relaxes |
  | Process killed (SIGKILL, out of memory) | at once | the guard relaxes |
  | `relax` from another shell | at once | the bridge of that state directory: e-stop over its socket; any other `aarnn-freenove` holder (`calibrate jog`, another user's bridge): SIGTERM through a pidfd, then `relax` relaxes the chips itself; a holder that is not `aarnn-freenove` is never signalled |

  "Relax" turns every servo output off: the legs go limp and a standing
  robot drops onto its belly (about 10 cm). "Sit" lowers the robot into the
  crouch over 3 s, then relaxes. A stop latches until `aarnn-freenove reset`,
  which only returns to disarmed.
- **The physical backstop is the battery switch.** The software cannot help
  if the whole Pi freezes, the kernel hangs or the I2C bus itself is stuck:
  the PCA9685s keep generating the last pulses on their own. The hardware
  thread's watchdog covers a stalled control loop, and the guard process
  (below) covers a killed or hung bridge process, but not a frozen machine.
  Keep a hand within reach of the LOAD (servo) battery switch whenever the
  servos are energised. A physical e-stop switch in the servo battery lead
  is the recommended hardware upgrade; a GPIO input hook for a button is
  already in place (`--estop-gpio`, off by default, see "E-stop button").
- **The PCA9685 output-enable (OE) pin** would disable every output in
  hardware. Freenove publishes no schematic, so whether the board wires OE
  to the Pi is unknown. Its code drives BCM 4 as `servo_power_disable`
  (high = off), which is either OE or a load switch; both read the same way.
  The bridge drives it only with `--servo-power-gpio 4`, after you have
  checked it (multimeter continuity from header pin 7 to PCA9685 pin 23, or
  servos limp with BCM 4 high). Once driven, the line is left high (off)
  when the process exits, and the guard drives it high too.

### Process safety: one owner, signals and the guard

- **One owner of the hardware, whichever user runs it.** `run`, `relax`,
  the `calibrate` tools that touch the bus and the guard take an exclusive
  `flock` on the I2C device node itself (`/dev/i2c-1`) before any bus
  access. That is the same lock for every user and every state directory:
  a `sudo aarnn-freenove run` next to the service is refused like any
  other second bridge, naming the holder's PID (read from the kernel's
  lock table). Never start a manual `run` while the systemd service runs.
- **The lock is advisory.** It keeps `aarnn-freenove` processes apart and
  nothing else: `i2cset`, `i2ctransfer`, a Python `smbus` script and the
  stock Freenove server do not take it and can write the PWM chips while
  the bridge runs. That is why step 3 disables and masks the stock server,
  and why `i2cdetect` (read-only probing) is the only I2C tool to run on
  the robot, and only while no bridge, `jog` or guard runs. A Pi 4 also
  lists `/dev/i2c-20` and `/dev/i2c-21`: those are the HDMI ports' DDC
  buses, separate adapters with nothing of the robot on them. The servo,
  IMU and ADC chips are on bus 1 only, which is what the lock covers.
- **`relax` stops whoever holds the bus, if it is `aarnn-freenove`.** With
  a bridge of the same state directory running, it sends that bridge an
  e-stop over its socket (the bridge stays up, disarmed). Any other holder
  (`calibrate jog`, a bridge started by another user or from another state
  directory) is first pinned with a pidfd, then checked to run
  `aarnn-freenove` (`/proc/PID/exe`), then sent SIGTERM through the pidfd,
  so a PID reused in between can never be signalled. Every servo-driving
  command handles SIGTERM by relaxing and exiting; then `relax` takes the
  bus and relaxes the chips itself. A holder running anything else is not
  signalled: `relax` names it and stops (stop it yourself, or switch the
  LOAD battery off). A holder that belongs to another user (root) cannot be
  checked or signalled: `relax` says so; use `sudo aarnn-freenove relax`.
- **Signals.** `run` and `calibrate jog` treat SIGINT, SIGTERM, SIGHUP (the
  SSH session or terminal went away) and SIGQUIT alike: e-stop, relax every
  servo, confirm, exit. **Ctrl-Z (SIGTSTP)** e-stops (relaxes) and does not
  suspend the process: a suspended bridge would leave the servos holding
  their last pulses. SIGTTIN and SIGTTOU are ignored, so a bridge started
  in the background is never stopped by the terminal.
- **The guard.** `run` and `calibrate jog` start a small guard process
  (`aarnn-freenove guard`, its own process group, ignoring terminal and
  stop signals). The bridge sends it a heartbeat every 50 ms while its
  control loop makes progress. If the heartbeat is missing for about
  300 ms (SIGSTOP, a debugger, a wedged control loop, an exit that takes
  more than 10 s), the guard kills the bridge (so it can never resume
  driving) and relaxes the robot. If the bridge dies any other way
  (SIGKILL, out of memory, a hung bus call, a panic), the guard takes the
  lock, which the kernel releases with the dead process, and writes
  ALL_LED_OFF plus every channel's full-off bit to both chips, retrying
  until both confirm. It never gives up silently: if the lock is still held
  after 5 s (a bus call stuck in the kernel keeps a dying process and its
  lock alive), it drives the servo-power line off (`--servo-power-gpio`,
  once verified) and logs `SERVOS NOT RELAXED YET ... switch the servo
  (LOAD) battery off` every 10 s until it can relax. Its reports go to the
  same terminal or journal (`{"guard": "relaxed", ...}`). The bridge
  watches the guard in turn: the guard echoes every heartbeat, and if it
  dies or echoes nothing for 0.5 s (stopped, wedged), the bridge e-stops
  and refuses to arm until it is restarted. The guard writes its reports
  from a separate thread, so a stalled journal or terminal never delays a
  relax. When the bridge is gone and another process holds the lock, the
  guard stands down only if that process runs `aarnn-freenove` (every one
  relaxes every servo when it starts); for any other holder it keeps
  waiting, cuts servo power and logs as for a stuck lock.
- **Run it where a hang-up cannot reach it**: in `tmux` on the robot
  (`tmux new -s hexapod`, detach with Ctrl-b d, reattach with `tmux attach
  -t hexapod`), or as the systemd service below. A hang-up still relaxes
  the robot, but it also ends the session.

### E-stop button

Wire the button **normally closed** between the chosen GPIO (for example
BCM 26) and ground; the bridge enables the internal pull-up. Closed = low =
run. Pressed (contact open) or a cut or unplugged wire = high = stop. Then
add `--estop-gpio 26` to `run` (and to `calibrate jog`). A normally open
button would fail unsafe and must not be used.

### What the presence code does and does not prove

The code is meant to show that the person arming can hear the robot (or
see its own screen, with `--presence-console`). It keeps a script, an agent
or a remote mistake on the robot's socket from arming it: the code is not
on the socket, stdout, stderr or the journal, it changes every time, a
guess has a 1 in 15 625 chance, and three wrong guesses lock arming out
for 10 minutes across restarts (at most 18 guesses an hour).

It is not a security boundary against a person who has the robot user's
login. That user can run commands as root (Raspberry Pi OS gives the first
user `sudo`), and root can read the bridge's memory, replace the binary,
listen to the buzzer GPIO or read the local console's screen buffer.
Physical presence is only proven by the e-stop button: fit it, and arming
also needs a press and release at the robot. The remaining risk, a person
with the robot user's login acting from elsewhere, is handled by keeping
that login to the operator, the robot's SSH on the LAN only with keys, and
the LOAD battery switch within reach whenever the robot is powered.

## 0. What you need

- The robot, both 2S battery packs charged (the kit has no on-board
  charging; charge the cells in an external charger).
- A stand: a box or block about 10 cm x 10 cm across and at least 15 cm
  tall, under the centre of the body, so that every leg can swing through its
  whole range without touching anything. Calibration and stand mode happen
  on it.
- A laptop on the same LAN, a multimeter, 1 m x 1 m of clear flat floor for
  the last stage.
- The engine host (laptop or a cluster node) with this repository built.

## 1. Power on and join the LAN

1. Use the Freenove image or Raspberry Pi OS (64-bit) on the Pi 4.
2. Configure Wi-Fi and SSH (Raspberry Pi Imager's advanced options, or
   `sudo raspi-config` on a console).
3. Enable I2C: `sudo raspi-config` -> Interface Options -> I2C, then check
   `/boot/firmware/config.txt` (older images: `/boot/config.txt`) contains
   `dtparam=i2c_arm=on` and `dtparam=i2c_arm_baudrate=400000`. Reboot.
4. Switch on the CTRL (Pi) battery first, then LOAD (servos).

## 2. Identify the robot and give it a name

1. On the Pi: `hostname -I` and `ip link show wlan0` (note the IP and MAC).
2. Choose a host name, for example `hexapod-01`, and set it with
   `sudo hostnamectl set-hostname hexapod-01`.
3. Until the swarmhpc follow-up adds a dnsmasq and inventory entry for the
   robot (a separate change, not part of this work), reach it by IP or
   `hexapod-01.local`.

## 3. Stop the stock Freenove server

The stock server (`Code/Server/main.py`) is started at desktop login by
`~/.config/autostart/start.desktop`, which runs `~/start.sh` (`sudo python
main.py`). It drives the same servos and must not run alongside the bridge.

The bridge's lock does not keep it out (the lock is advisory, see
"Process safety"), so disable it and mask it, so that nothing starts it
again:

```bash
mkdir -p ~/freenove-disabled
mv ~/.config/autostart/start.desktop ~/freenove-disabled/   # stop autostart
printf '[Desktop Entry]\nHidden=true\n' > ~/.config/autostart/start.desktop  # mask it
chmod -x ~/start.sh                                         # its script
systemctl list-unit-files | grep -i -E "freenove|hexapod"   # any unit?
#   for each unit listed: sudo systemctl disable --now <unit>
#                         sudo systemctl mask <unit>
crontab -l; sudo crontab -l                                 # no @reboot line for main.py
ps -eo pid,args | grep "[m]ain.py"                           # find it
sudo kill <PID>                                              # stop it by PID
sudo reboot
```

Never run `i2cset`, `i2ctransfer` or a Python I2C script on the robot
while the bridge, `calibrate jog` or a guard runs.

After the reboot, check nothing runs and every chip answers:

```bash
ps -eo pid,args | grep "[m]ain.py"     # no output
sudo apt list --installed i2c-tools    # if missing: sudo apt install i2c-tools
sudo i2cdetect -y 1                    # expect 40, 41, 48, 68
```

If 48 is missing and 4f is present, the board carries the older PCF8591
ADC, which this bridge does not read: battery readings will fail and the
robot will refuse to arm. Report it; do not work around it.

## 4. Build and deploy

The crate's dependencies are small. First check the Pi's C library:
`ldd --version` on the Pi (Raspberry Pi OS Bookworm ships glibc 2.36,
Trixie 2.41).

**A. Cross-compile on the laptop**, only when the Pi has glibc 2.39 or
newer. The `aarch64-unknown-linux-gnu` Rust target and
`aarch64-linux-gnu-gcc` were present on the build laptop, and this build was
checked on 17 Dec (4.4 MB binary). That binary needs `GLIBC_2.39`, for the
pidfd process calls that Rust's standard library links against the laptop's
newer cross C library. On Bookworm it fails at start with `version
GLIBC_2.39 not found`: use route B there. If the linker is missing, install
your distribution's `gcc-aarch64-linux-gnu` package.

```bash
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
  cargo build --release -p aarnn-body-freenove --features rpi \
  --target aarch64-unknown-linux-gnu
scp target/aarch64-unknown-linux-gnu/release/aarnn-freenove pi@hexapod-01.local:~/
```

**B. Build on the Pi** (the default on Bookworm; about 10 to 20 minutes
on a Pi 4):

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
git clone <this repository> && cd aarnn_rust
cargo build --release -p aarnn-body-freenove --features rpi
cp target/release/aarnn-freenove ~/
```

Then on the Pi: `~/aarnn-freenove --help`, `~/aarnn-freenove contract`
(prints the digests, the provenance of every sensory channel and the
joint-to-servo map) and `~/aarnn-freenove relax` (all servo outputs off).

## 5. Calibrate (on the stand)

The calibration file lives in `~/.local/state/aarnn-freenove/` with the
stand acceptance and the control socket. Its digest is written into every
recording; changing it requires a new stand session before floor mode.

```bash
./aarnn-freenove calibrate init        # documented defaults, all unverified
./aarnn-freenove calibrate battery --load-v <V> --pi-v <V>
./aarnn-freenove calibrate imu
./aarnn-freenove calibrate jog
./aarnn-freenove calibrate show        # "floor ready: Ok(())" when complete
```

- **battery**: measure each pack at its terminals with the multimeter and
  pass the readings. The two ADC channels must agree within 5 %.
- **pwm** (recommended; needs an oscilloscope, a logic analyser or a
  multimeter with a frequency range). The PCA9685's internal oscillator is
  only nominally 25 MHz, and every pulse scales with it. In `calibrate
  jog`, `zero` one joint and measure the frequency on that servo's signal
  wire (signal to ground). The defaults program PRE_SCALE 121, so the real
  oscillator is `f x 4096 x 122` (50.0 Hz measured means 24.99 MHz). Put
  that value in `oscillator_hz` of the calibration file and check with
  `calibrate show` (it accepts 23..27 MHz; a changed calibration needs a
  new stand session). Without an instrument, a coarse check: command
  `q -45` and `q +45` on one joint and measure the swing with a protractor;
  if it is more than about 5 % away from 90 degrees, measure properly
  before floor mode. Unmeasured, the residual is up to about 2700 us for a
  pulse commanded as 2500 us (see "Every command is shaped").
- **imu**: place the robot level and still, press Enter; lift the head end
  30 to 45 degrees and hold, press Enter. The tool derives the sensor-to-body
  axes and the gyro bias and asks before saving.
- **jog** (robot on the stand, type `CALIBRATE ON STAND`). The twin's zero
  pose, `pose calib`, is: every coxa pointing straight out from its mount
  (radial), every femur horizontal, every tibia vertical (at right angles
  to its femur). Work leg by leg:
  1. `pose calib` (each leg snaps to its zero pose, one leg at a time).
  2. `sel lf_coxa`, then `off +1` / `off -1` until the joint matches the zero
     pose. Repeat for all 18 joints (`list` shows them).
  3. `dir` on every joint: it moves +10 degrees and states what you should
     see; answer `y`, or `f` if it moved the other way (then re-check the
     offset).
  4. `sweep` on every joint: it moves slowly to the lower limit, the upper
     limit and back to zero. Answer `y` only if nothing touched. Tighten a
     limit with `min <deg>` or `max <deg>` and sweep again.
  5. `verify directions`, `verify offsets`, `verify limits`, `save`, `quit`.
  Every jog command is clamped to the joint's limits, and the driver clamps
  every pulse to 500..2500 us. `off` and `dir` (flip) re-validate the whole
  calibration first: a change that would put a limit outside the servo's
  0..180 deg is refused. Ctrl-C, a closed terminal (SIGHUP), SIGTERM
  (including `aarnn-freenove relax` from another shell) or SIGQUIT relax
  every servo at once and end the session; Ctrl-Z relaxes every servo and
  keeps the session (re-energise with `zero`); if `jog` stops or dies any
  other way, its guard relaxes them.

## 6. Start a brain

The brain speaks the strict AER1 reference protocol of
`examples/nn_tcp_server.rs`. Its endpoint must be a loopback address on the
machine running the bridge: reach a remote engine through an SSH tunnel.

On the engine host:

```bash
# The builder needs the root network.json template and the depth probe,
# which in turn needs the growth3d and morpho features.
cargo build --release --features ui,robot_io,growth3d,morpho \
  --example celegans_depth_probe --example nn_tcp_server
python3 scripts/build_hexapod_cpg_network_json.py \
  --output target/qa/hexapod_cpg.json --config-out target/qa/hexapod_cpg.config.json
./target/release/aarnn-freenove brain-file --port 7071 --brain-id hexapod-01 --out brain.json
NM_AER_REFERENCE_CONTRACT=brain.json ./target/release/examples/nn_tcp_server \
  --tcp 127.0.0.1:7071 --model aarnn --learning aarnn \
  --config target/qa/hexapod_cpg.config.json \
  --network target/qa/hexapod_cpg.json
```

On the Pi: copy `brain.json` across and open the tunnel in its own
terminal: `ssh -N -L 7071:127.0.0.1:7071 <user>@<engine-host>`.

A brain grown on the twin connects the same way; only the network file
changes.

## 7. Shadow mode (actuators off)

Terminal 1, on the robot, inside `tmux` (the run console; Enter = e-stop,
`q` = disarm and quit):

```bash
tmux new -s hexapod
./aarnn-freenove run --brain brain.json --record ~/hexapod-runs
```

Presence codes are beeped by the robot. With a screen on the robot's HDMI
port and a console logged in on it, add `--presence-console /dev/tty1` to
show them there too (the file must exist and be writable by the bridge's
user; it is never created). The bridge opens it with `O_NOCTTY`, so the
service (which has no controlling terminal) never acquires tty1 and the
robot's keyboard (Ctrl-C, Ctrl-Z) or a getty starting there can never
signal it, and with `O_NONBLOCK` from a separate thread, so a paused or
scrolled console (Ctrl-S) drops the line instead of stalling the control
loop; the code is still beeped.

Terminal 2:

```bash
./aarnn-freenove status          # link ready, IMU, batteries, attitude
./aarnn-freenove shadow on       # commands computed and logged, never sent
./aarnn-freenove status          # recent_events lists any would-be stops
./aarnn-freenove shadow off
```

Run a few minutes. The recording's `shadow_q` holds what would have been
commanded. To compare with the twin driven by exactly the same brain
outputs (see "Sim-to-real" below), run the twin against `replay-brain`.

## 8. Stand mode

Robot on the stand, feet clear. In terminal 2:

```bash
./aarnn-freenove arm --mode stand
```

After the phrase, the robot beeps a 6-digit presence code twice: count
the beeps of each digit (1 to 5, a longer pause between digits), press and
release the e-stop button if one is fitted, then type the code. Expect:
1.5 s of beeps; the legs energise one at a time into the crouch;
after 1 s the network's targets blend in over 3 s. Watch for any joint
moving the wrong way or hitting anything: e-stop at once (Enter in
terminal 1). Let it run at least 60 s without a stop, then:

```bash
./aarnn-freenove disarm          # stand mode relaxes at once
./aarnn-freenove accept-stand    # unlocks floor mode for this calibration
```

## 9. E-stop drill (on the stand, before any floor run)

Arm stand mode before each item and check that every servo goes limp,
`status` shows `estopped` with the expected reason, and `reset` returns
to `disarmed`:

1. Enter in the run console (`operator`).
2. `./aarnn-freenove estop` from terminal 2 (`operator`).
3. Stop the brain on the engine host, or close the SSH tunnel (`link_loss`
   or `link_fault`, within 200 ms).
4. Tilt the stand by more than 12 degrees (`tilt`).
5. Switch off the LOAD battery: the servos go limp at once by hardware;
   the bridge then reads the pack as empty and stops (`battery_low`, 1 s).
6. Ctrl-C in terminal 1: the bridge e-stops, relaxes and exits.
7. Start it again, arm, then `kill -HUP <pid>` from terminal 2 with the
   PID from the bridge's first line (`{"bridge":"starting","pid":...}`; the
   guard has its own PID, leave it alone): the bridge e-stops, relaxes and
   exits, and the guard reports nothing.
8. Start it again, arm, then Ctrl-Z in terminal 1: the robot relaxes
   (`operator`) and the bridge keeps running (`status` answers).
9. Start it again, arm, then `kill -STOP <pid>`: within about half a second
   the guard reports `no heartbeat from the bridge ... killed it` and the
   servos go limp.
10. Start it again, arm, then `kill -STOP <guard pid>` (from
    `{"guard":"started","pid":...}`): within about half a second the
    bridge logs `"guard": "silent"`, e-stops, and refuses to arm.
    `kill -KILL <guard pid>`, then Ctrl-C the bridge and start it again.
11. `./aarnn-freenove relax` from terminal 2 while armed: an e-stop.
12. With an e-stop button fitted: press it (`button`), then unplug its wire
    while disarmed and check `status` shows `"button": true`.

If any item does not behave as described, stop here and report it.

## 10. Supervised floor walking

Only with a verified calibration (`calibrate show`) and an accepted stand
session. Put the robot on the floor, lying on its belly, in the clear area.
Stay within reach of the LOAD switch.

```bash
./aarnn-freenove arm --mode floor
```

After the phrase, the robot beeps the presence code twice (count the
beeps of each digit; with `--presence-console` it is also on the robot's
screen); press and release the e-stop button if one is fitted, then type
the code.
The legs energise into the crouch and the CPG's stance blends in over 3 s;
the robot rises and walks as the network drives it. `./aarnn-freenove
disarm` sits the robot down over 3 s, then relaxes. Link loss, a low
battery or an out-of-range command also sit first; a tilt past 35 degrees,
free fall or an operator e-stop relax at once.

Keep the first floor runs short (a minute) and recorded.

## 11. Rollback

```bash
./aarnn-freenove relax                                       # outputs off
mv ~/freenove-disabled/start.desktop ~/.config/autostart/    # stock autostart back
sudo reboot
```

The bridge keeps its state in `~/.local/state/aarnn-freenove/` and its
recordings where `--record` pointed; delete them to remove all traces. If
the bridge was installed as a service (below), `sudo systemctl disable --now
aarnn-freenove` first.

## Optional: run as a service

Starting the bridge at boot is safe because it always starts disarmed;
arming still needs a person at the robot. With the service enabled, do not
start `run` by hand, as any user (the lock on `/dev/i2c-1` refuses it);
use `systemctl stop` first. The service's output, including the guard's
reports, is in `journalctl -u aarnn-freenove` (presence codes never are).
`ExecStopPost` runs `relax` after every stop; it waits for a guard that is
still relaxing.

```ini
# /etc/systemd/system/aarnn-freenove.service
[Unit]
Description=AARNN Freenove hexapod bridge (starts disarmed)
After=network-online.target

[Service]
User=pi
ExecStart=/home/pi/aarnn-freenove run --brain /home/pi/brain.json --record /home/pi/hexapod-runs
ExecStopPost=/home/pi/aarnn-freenove relax
Restart=on-failure

[Install]
WantedBy=multi-user.target
```

## Sim-to-real

- **Recording** (`--record DIR`): `aarnn-freenove-run-v1` JSON lines. The
  header carries the model and IO digests, the calibration and its digest,
  the servo model (latency, deadband, backlash, speed), the safety settings
  and the provenance of every sensory channel. Every row (default every 10th
  frame, 50 Hz) carries the 38 sensory values with the list of channels fed
  a neutral value, the joint estimates and a full MuJoCo `qpos`, the
  supervisor's commands, the decoded network targets, the servo pulses, the
  IMU, attitude, batteries and sonar, the link counters and the safety
  events. Every brain reply the robot received is kept (not subsampled).
- **Kinematic replay in the twin**: rows carry `time_s` and `qpos`, so
  `aarnn-mujoco --replay RUN.jsonl --video run.mp4` renders a real run in
  the twin's body (root height and attitude are estimates; there is no
  odometry).
- **Dynamic replay**: `aarnn-freenove replay-brain --from RUN.jsonl --port
  7072` serves the recorded brain outputs over AER1; run the twin against it
  in lock step with a trace, then `aarnn-freenove compare RUN.jsonl
  TWIN_TRACE.jsonl` reports per-channel and per-joint error, correlation,
  best lag and gait frequency. Both bodies then received identical motor
  commands, so the differences are the body's.
- The servo parameters in the calibration (`latency_ms` 20, `deadband_deg`
  0.45, `backlash_deg` 1.0, `speed_dps` 353) are the twin's servo class and
  are unverified for the kit's servos; the comparison's lag and amplitude
  are how to measure them.

## What the robot cannot sense (versus the twin)

| Twin channel | Real robot | Value sent |
|---|---|---|
| 18 joint angles | no servo feedback: efference copy (command through the servo model), **estimated** | estimate; while a servo is relaxed the last estimate (flagged invalid in recordings) |
| 6 foot contacts | no foot switches: kinematic estimate (lowest feet within 1 cm on a flat floor, floor mode only), **estimated** | estimate, 0 off the floor |
| accelerometer x/y/z | MPU-6050, **measured** (the twin also reads body-frame specific force) | measured; neutral (level, at rest) if stale |
| gyro x/y/z | MPU-6050, **measured** | measured; neutral 0 if stale |
| camera on/off | Pi camera centre-patch luminance with `--camera`, **measured**; otherwise **unavailable** | the shared event cell; 0 (no event) when unavailable |
| ultrasonic left/right | one HC-SR04 facing forward feeds both, **measured** | `1 - d/3 m`; 0 (nothing in range) if no echo |
| needs energy | LOAD pack voltage between 6.4 V (empty) and 8.4 V (full), **measured** proxy | 1 if unread |
| needs consume | the kit cannot feed itself, **constant** | 0 |
| needs cue left/right | no food sources in the real room, **unavailable** | 0 |

No channel is dropped and the I/O count is identical to the twin's. A
neutral value is the twin's reading of a level body at rest with nothing
nearby, never silence. Recommended hardware additions, each with a hook in
`sensors::SensorPipeline` that switches the channel to **measured**: foot
switches (6 GPIO inputs), per-leg servo current sensing (INA219 class), and
feedback servos with a position output (an ADC per joint).

## Hardware facts relied on

All in `crates/aarnn-body-freenove/data/freenove_hexapod_map.json`, each
with its source (Freenove's public repository at a pinned commit, and the
chip datasheets). Freenove's code is CC BY-NC-SA 3.0 and was not copied;
the drivers are written from the datasheets. Items marked unverified there
(IMU axis orientation, ADC divider scale, servo-power GPIO 4, servo model)
are what the calibration steps measure.

## Tests

`cargo test -p aarnn-body-freenove` runs, against the simulated robot: the
drivers at register level (including writes cut short by a NACK, a frozen
or sleeping IMU, a board left driving by the stock server), every stop path
above (`tests/safety_triggers.rs`, including a full-range wild brain, the
presence code and its lockout, a panicking and a hung driver call), the
socket's e-stop path, the hardware lock on the device, the presence record
(only a missing one is a clean slate), the local console's open that never
blocks, and stand acceptance (`tests/control_socket.rs`), the real process on a
simulated board shared through a file (`tests/process.rs`: SIGHUP, SIGKILL
and SIGSTOP while armed with the guard relaxing the driven servos, Ctrl-Z,
a wedged control loop, a dead and a stopped guard, a second bridge under
another HOME, `relax` against a running bridge, against `calibrate jog`
and against a foreign lock holder it must not signal, `quit` and SIGHUP
together on a failing bus, the presence code never on stderr and the
local console never becoming the bridge's controlling terminal), the
hexapod CPG
network's recorded outputs through the whole bridge
(`tests/cpg_bridge.rs`: gait commands stay inside limits and slew),
recording and replay round trips, and the body-contract checks. `scripts/qa/test_simulator_content.py` checks the real-robot joint
map against the twin's joint contract.
