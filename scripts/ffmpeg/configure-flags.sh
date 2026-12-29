#!/usr/bin/env bash
# Shared FFmpeg configure flags for Squeeze sidecars.
# FFmpeg splits --enable-demuxer=a,b on commas — use short names only (mov, matroska).
# build.sh fails if configure does not know a name, and verify-capabilities.sh
# checks every name here against the built binary.

# shellcheck disable=SC2034
SQUEEZE_FFMPEG_CONFIGURE_FLAGS=(
  --disable-everything
  --disable-autodetect
  --disable-network
  --disable-debug
  --disable-doc
  --disable-htmlpages
  --disable-manpages
  --disable-podpages
  --disable-txtpages
  --disable-indevs
  --disable-outdevs
  --disable-devices
  --disable-hwaccels
  --disable-ffplay

  --enable-gpl
  --enable-static
  --disable-shared
  --enable-runtime-cpudetect
  --enable-pic

  --enable-ffmpeg
  --enable-ffprobe

  --enable-avcodec
  --enable-avformat
  --enable-avutil
  --enable-avfilter
  --enable-swscale
  --enable-swresample

  --enable-libx264
  --enable-libdav1d
  # png and compressed mov headers need zlib; autodetect is off.
  --enable-zlib
  # Color conversion for the zscale filter.
  --enable-libzimg

  --enable-protocol=file
  --enable-protocol=pipe
  --enable-protocol=data

  --enable-demuxer=mov
  --enable-demuxer=matroska
  --enable-demuxer=avi
  --enable-demuxer=asf
  --enable-demuxer=flv
  --enable-demuxer=image2
  --enable-demuxer=gif
  --enable-demuxer=mpegts
  --enable-demuxer=mpegps
  --enable-demuxer=mpegvideo
  --enable-demuxer=ogg
  --enable-demuxer=mxf
  --enable-demuxer=dv
  --enable-demuxer=wav

  --enable-muxer=mp4
  --enable-muxer=mov
  --enable-muxer=null

  --enable-parser=h264
  --enable-parser=hevc
  --enable-parser=aac
  --enable-parser=aac_latm
  --enable-parser=mpegaudio
  --enable-parser=opus
  --enable-parser=vorbis
  --enable-parser=vp8
  --enable-parser=vp9
  --enable-parser=av1
  --enable-parser=mpeg4video
  --enable-parser=mpegvideo
  --enable-parser=ac3
  --enable-parser=flac
  --enable-parser=vc1
  --enable-parser=mjpeg
  --enable-parser=vp3
  --enable-parser=dca
  --enable-parser=mlp
  --enable-parser=dvaudio
  --enable-parser=dnxhd
  --enable-parser=dirac

  --enable-decoder=h264
  --enable-decoder=hevc
  --enable-decoder=vp8
  --enable-decoder=vp9
  --enable-decoder=av1
  --enable-decoder=mpeg4
  --enable-decoder=mpeg1video
  --enable-decoder=mpeg2video
  --enable-decoder=mjpeg
  --enable-decoder=wmv1
  --enable-decoder=wmv2
  --enable-decoder=wmv3
  --enable-decoder=vc1
  --enable-decoder=flv
  --enable-decoder=h263
  --enable-decoder=msmpeg4v1
  --enable-decoder=msmpeg4v2
  --enable-decoder=msmpeg4v3
  --enable-decoder=theora
  --enable-decoder=prores
  --enable-decoder=png
  --enable-decoder=gif
  --enable-decoder=libdav1d
  --enable-decoder=h263p
  --enable-decoder=vp6
  --enable-decoder=vp6f
  --enable-decoder=vp6a
  --enable-decoder=dvvideo
  --enable-decoder=dnxhd
  --enable-decoder=qtrle
  --enable-decoder=rawvideo
  --enable-decoder=v210
  --enable-decoder=mjpegb
  --enable-decoder=svq1
  --enable-decoder=svq3
  --enable-decoder=cinepak
  --enable-decoder=msrle
  --enable-decoder=msvideo1
  --enable-decoder=huffyuv
  --enable-decoder=ffvhuff
  --enable-decoder=ffv1
  --enable-decoder=utvideo

  --enable-decoder=aac
  --enable-decoder=aac_latm
  --enable-decoder=mp3
  --enable-decoder=mp3float
  --enable-decoder=mp2
  --enable-decoder=opus
  --enable-decoder=vorbis
  --enable-decoder=flac
  --enable-decoder=ac3
  --enable-decoder=eac3
  --enable-decoder=wmav1
  --enable-decoder=wmav2
  --enable-decoder=alac
  --enable-decoder=pcm_s16le
  --enable-decoder=pcm_s16be
  --enable-decoder=pcm_s24le
  --enable-decoder=pcm_s32le
  --enable-decoder=pcm_f32le
  --enable-decoder=pcm_bluray
  --enable-decoder=pcm_dvd
  --enable-decoder=pcm_s24be
  --enable-decoder=pcm_s32be
  --enable-decoder=pcm_f32be
  --enable-decoder=pcm_f64le
  --enable-decoder=pcm_f64be
  --enable-decoder=pcm_u8
  --enable-decoder=pcm_s8
  --enable-decoder=pcm_alaw
  --enable-decoder=pcm_mulaw
  --enable-decoder=adpcm_ima_wav
  --enable-decoder=adpcm_ima_qt
  --enable-decoder=adpcm_ms
  --enable-decoder=mp1
  --enable-decoder=mp1float
  --enable-decoder=amrnb
  --enable-decoder=amrwb
  --enable-decoder=dca
  --enable-decoder=truehd
  --enable-decoder=mlp
  --enable-decoder=wmapro
  --enable-decoder=wmalossless

  --enable-encoder=libx264
  --enable-encoder=aac
  # Decode-only checks: ffmpeg -i file -f null -
  --enable-encoder=wrapped_avframe
  --enable-encoder=pcm_s16le

  --enable-filter=scale
  --enable-filter=fps
  --enable-filter=null
  --enable-filter=anull
  --enable-filter=aresample
  --enable-filter=format
  --enable-filter=aformat
  --enable-filter=setparams
  # Deinterlacer for camcorder, DV and DVD sources.
  --enable-filter=bwdif
  # HDR to SDR.
  --enable-filter=zscale
  --enable-filter=tonemap
  --enable-filter=sidedata

  --enable-bsf=aac_adtstoasc
  --enable-bsf=h264_mp4toannexb
  --enable-bsf=hevc_mp4toannexb
  --enable-bsf=extract_extradata
  --enable-bsf=null
  --enable-bsf=vp9_superframe
  --enable-bsf=vp9_superframe_split
  --enable-bsf=av1_frame_merge
  --enable-bsf=av1_frame_split
  --enable-bsf=filter_units
)
