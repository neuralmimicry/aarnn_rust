#!/bin/bash
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
# Compose the fly-pair showcase: MuJoCo pair (left, 1920x1080) | male UI (top right) / female UI
# (bottom right), each UI 1632x540 cropped from a 1920x540 window; 50 fps; 60 s.
# usage: compose.sh ROBOT.mp4 MALE_FRAMES_DIR FEMALE_FRAMES_DIR OUT.mp4 [SECONDS]
set -euo pipefail
R=$1; M=$2; F=$3; OUT=$4; S=${5:-60}
FONT=/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf
FONTB=/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf
box="box=1:boxcolor=black@0.55:boxborderw=8"
title="Drosophila melanogaster pair in a courtship chamber - AARNN connectome brains in closed loop, MuJoCo, real time"
# Brain captions (override for other networks); ':' and ',' need no escaping inside text='...'.
MALE_LABEL=${MALE_LABEL:-male CNS v1.0 connectome, 12,007 cells}
FEMALE_LABEL=${FEMALE_LABEL:-BANC v888 connectome, 12,006 cells}
nice -n 10 ffmpeg -loglevel error -y \
  -i "$R" \
  -framerate 50 -start_number 0 -i "$M/frame_%06d.png" \
  -framerate 50 -start_number 0 -i "$F/frame_%06d.png" \
  -filter_complex "\
[0:v]trim=start_frame=1,setpts=PTS-STARTPTS,fps=50,\
drawtext=fontfile=$FONT:text='$title':x=20:y=h-46:fontsize=24:fontcolor=white:$box,\
drawtext=fontfile=$FONT:text='t = %{eif\:t+0.02\:d}.%{eif\:mod((t+0.02)*100\,100)\:d\:2} s sim time (1\:1)':x=20:y=18:fontsize=26:fontcolor=white:$box[robot];\
[1:v]crop=1632:540:0:0,\
drawtext=fontfile=$FONTB:text='MALE brain':x=16:y=h-74:fontsize=26:fontcolor=white:$box,\
drawtext=fontfile=$FONT:text='$MALE_LABEL':x=16:y=h-34:fontsize=18:fontcolor=white:$box[male];\
[2:v]crop=1632:540:0:0,\
drawtext=fontfile=$FONTB:text='FEMALE brain':x=16:y=h-74:fontsize=26:fontcolor=white:$box,\
drawtext=fontfile=$FONT:text='$FEMALE_LABEL':x=16:y=h-34:fontsize=18:fontcolor=white:$box[female];\
[male][female]vstack[ui];[robot][ui]hstack=shortest=1,format=yuv420p[v]" \
  -map "[v]" -t "$S" -r 50 -c:v libx264 -preset slow -crf ${CRF:-20} -movflags +faststart "$OUT"
ffprobe -v error -show_entries stream=width,height,r_frame_rate,nb_frames -show_entries format=duration -of compact "$OUT"
