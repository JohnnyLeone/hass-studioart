# Bluetooth AAC reference signals

These short synthetic fixtures were generated with FFmpeg 9.1. The stereo
channels have distinct frequencies and amplitudes to reveal swaps or gain
errors. To regenerate, run in an empty directory.

```sh
for rate in 44100 48000; do
ffmpeg -v error -f lavfi -i "aevalsrc=0.25*sin(2*PI*997*t)|0.125*sin(2*PI*2111*t):s=$rate" -frames:a 5 -c:a aac -profile:a aac_low -b:a 192k -f latm stereo-$rate.latm || exit 1
done
ffmpeg -v error -f lavfi -i "aevalsrc=0.2*sin(2*PI*997*t):s=48000" -frames:a 4 -c:a aac -profile:a aac_low -b:a 96k -f latm mono-48000.latm
```

For the reference samples in [aac.rs](../aac.rs), decode each file with
`ffmpeg -v error -i FILE -f f32le -`. For 44.1 kHz input, add `-ar 48000`
before `-f` to match player output. Read frames 1250, 2050 and 3000
(zero-based), multiply each float by 32768 and round. The test allows a
small difference for independent decoders and resampling filters.
