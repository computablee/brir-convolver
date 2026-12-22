// Plays quiet stereo noise to a device until killed, so that compare.sh measures the apps with sound to convolve:
// with silence there is little to do, and versions differ in how much of it they skip.
//   Usage: noise <device UID>
#include <AudioToolbox/AudioToolbox.h>
#include <stdio.h>

static void fill(void *user, AudioQueueRef queue, AudioQueueBufferRef buffer) {
    (void)user;
    static uint64_t s = 0x9E3779B97F4A7C15u;
    float *x = buffer->mAudioData;
    for (UInt32 i = 0; i < buffer->mAudioDataBytesCapacity / 4; i++) {
        s ^= s << 13, s ^= s >> 7, s ^= s << 17;
        x[i] = ((float)(s >> 40) / (1 << 24) - 0.5f) * 0.2f; // peaks at −20 dBFS
    }
    buffer->mAudioDataByteSize = buffer->mAudioDataBytesCapacity;
    AudioQueueEnqueueBuffer(queue, buffer, 0, NULL);
}

int main(int argc, char **argv) {
    if (argc != 2) return 2;
    AudioStreamBasicDescription f = {
        .mSampleRate = 48000, .mFormatID = kAudioFormatLinearPCM, .mFormatFlags = kAudioFormatFlagsNativeFloatPacked,
        .mBytesPerPacket = 8, .mFramesPerPacket = 1, .mBytesPerFrame = 8, .mChannelsPerFrame = 2, .mBitsPerChannel = 32};
    AudioQueueRef queue;
    CFStringRef uid = CFStringCreateWithCString(NULL, argv[1], kCFStringEncodingUTF8);
    OSStatus st = AudioQueueNewOutput(&f, fill, NULL, NULL, NULL, 0, &queue);
    // Never falls back to another device: the noise is for the surround device, not for the listener.
    if (!st) st = AudioQueueSetProperty(queue, kAudioQueueProperty_CurrentDevice, &uid, sizeof uid);
    for (int i = 0; !st && i < 3; i++) {
        AudioQueueBufferRef buffer;
        st = AudioQueueAllocateBuffer(queue, 4800 * 8, &buffer);
        if (!st) fill(NULL, queue, buffer);
    }
    if (!st) st = AudioQueueStart(queue, NULL);
    if (st) return fprintf(stderr, "noise: can't play to %s (%d)\n", argv[1], (int)st), 1;
    CFRunLoopRun();
}
