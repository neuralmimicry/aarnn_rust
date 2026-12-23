#!/bin/bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
# Compose the fly-pair showcase: MuJoCo pair (left, 1920x1080) | male UI (top right) / female UI
# (bottom right), each UI 1632x540 cropped from a 1920x540 window; 50 fps; 60 s.
# usage: compose.sh ROBOT.mp4 MALE_FRAMES_DIR FEMALE_FRAMES_DIR OUT.mp4 [SECONDS]
# Resumable: PART_S (10) seconds at a time into OUT.parts/, a part already there is kept;
# then they are joined. Under its own name a part, or OUT.mp4, is complete.
set -euo pipefail
R=$1; M=$2; F=$3; OUT=$4; S=${5:-60}
PART_S=${PART_S:-10}
FONT=/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf
FONTB=/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf
box="box=1:boxcolor=black@0.55:boxborderw=8"
# The caption under the robot pane (TITLE overrides it, e.g. to mark a diagnostic preview).
title=${TITLE:-"Drosophila melanogaster pair in a courtship chamber - AARNN connectome brains in closed loop, MuJoCo, real time"}
# Brain captions (override for other networks). Inside text='...' a ',' needs no escaping but
# a ':' does: the quotes protect it from the filtergraph, not from drawtext's own option
# parser (a TITLE with "diagnostic: ..." broke the 23 Dec preview's compose), so every ':'
# and the backslash itself are escaped here; a "'" cannot be quoted at all and is dropped.
MALE_LABEL=${MALE_LABEL:-male CNS v1.0 connectome, 12,007 cells}
FEMALE_LABEL=${FEMALE_LABEL:-BANC v888 connectome, 12,006 cells}
esc() { local s=${1//\\/\\\\}; s=${s//\'/}; printf '%s' "${s//:/\\:}"; }
title=$(esc "$title"); MALE_LABEL=$(esc "$MALE_LABEL"); FEMALE_LABEL=$(esc "$FEMALE_LABEL")
# FOOTNOTE: one small line above the caption (e.g. a known gap of the model), none when empty.
note=""
[ -n "${FOOTNOTE:-}" ] && note="drawtext=fontfile=$FONT:text='$(esc "$FOOTNOTE")':x=20:y=h-84:fontsize=17:fontcolor=white:$box,"
publish() { sync "$1"; mv -f "$1" "$2"; sync "$(dirname "$2")"; }
parts=$OUT.parts
mkdir -p "$parts"
: > "$parts/list.txt"
total=$(( S * 50 )); per=$(( PART_S * 50 ))
for (( a = 0; a < total; a += per )); do
  n=$(( total - a < per ? total - a : per ))
  part=$(printf '%s/part_%06d_%06d.mp4' "$parts" "$a" "$n")
  printf "file '%s'\n" "$(readlink -f "$part")" >> "$parts/list.txt"
  [ -e "$part" ] && continue
  t=$(( a / 50 ))
  nice -n 10 ffmpeg -loglevel error -y \
    -i "$R" \
    -framerate 50 -start_number "$a" -i "$M/frame_%06d.png" \
    -framerate 50 -start_number "$a" -i "$F/frame_%06d.png" \
    -filter_complex "\
[0:v]trim=start_frame=$(( a + 1 )),setpts=PTS-STARTPTS,fps=50,${note}\
drawtext=fontfile=$FONT:text='$title':x=20:y=h-46:fontsize=24:fontcolor=white:$box,\
drawtext=fontfile=$FONT:text='t = %{eif\:t+$t.02\:d}.%{eif\:mod((t+0.02)*100\,100)\:d\:2} s sim time (1\:1)':x=20:y=18:fontsize=26:fontcolor=white:$box[robot];\
[1:v]crop=1632:540:0:0,\
drawtext=fontfile=$FONTB:text='MALE brain':x=16:y=h-74:fontsize=26:fontcolor=white:$box,\
drawtext=fontfile=$FONT:text='$MALE_LABEL':x=16:y=h-34:fontsize=18:fontcolor=white:$box[male];\
[2:v]crop=1632:540:0:0,\
drawtext=fontfile=$FONTB:text='FEMALE brain':x=16:y=h-74:fontsize=26:fontcolor=white:$box,\
drawtext=fontfile=$FONT:text='$FEMALE_LABEL':x=16:y=h-34:fontsize=18:fontcolor=white:$box[female];\
[male][female]vstack[ui];[robot][ui]hstack=shortest=1,format=yuv420p[v]" \
    -map "[v]" -frames:v "$n" -r 50 -c:v libx264 -preset slow -crf ${CRF:-20} "$parts/.tmp.mp4"
  publish "$parts/.tmp.mp4" "$part"
done
tmp=$(dirname "$OUT")/.tmp_$(basename "$OUT")
ffmpeg -loglevel error -y -f concat -safe 0 -i "$parts/list.txt" -c copy -movflags +faststart "$tmp"
publish "$tmp" "$OUT"
ffprobe -v error -show_entries stream=width,height,r_frame_rate,nb_frames -show_entries format=duration -of compact "$OUT"
