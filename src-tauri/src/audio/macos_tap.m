#import <Foundation/Foundation.h>
#import <CoreAudio/CoreAudio.h>
#import <CoreAudio/AudioHardwareTapping.h>
#import <CoreAudio/CATapDescription.h>

typedef void (*nv_tap_callback_t)(const float *samples, uint32_t sample_count, uint32_t sample_rate, uint32_t channels, void *userdata);

typedef struct {
    AudioObjectID tap_id;
    AudioDeviceID agg_device_id;
    AudioDeviceIOProcID io_proc_id;
    uint32_t sample_rate;
    uint32_t channels;
    nv_tap_callback_t callback;
    void *userdata;
} nv_macos_tap_t;

nv_macos_tap_t *nv_macos_tap_start(nv_tap_callback_t callback, void *userdata, int32_t *out_status) {
    if (out_status) *out_status = 0;

    if (@available(macOS 14.2, *)) {
        @autoreleasepool {
            CATapDescription *tapDesc = [[CATapDescription alloc] initStereoGlobalTapButExcludeProcesses:@[]];
            tapDesc.UUID = [NSUUID UUID];
            tapDesc.privateTap = YES;
            tapDesc.muteBehavior = CATapUnmuted;

            AudioObjectID tapID = kAudioObjectUnknown;
            OSStatus status = AudioHardwareCreateProcessTap(tapDesc, &tapID);
            if (status != noErr || tapID == kAudioObjectUnknown) {
                if (out_status) *out_status = (int32_t)status;
                return NULL;
            }

            // Query tap audio format
            AudioStreamBasicDescription asbd;
            memset(&asbd, 0, sizeof(asbd));
            UInt32 propSize = sizeof(asbd);
            AudioObjectPropertyAddress fmtAddr = {
                kAudioTapPropertyFormat,
                kAudioObjectPropertyScopeGlobal,
                kAudioObjectPropertyElementMain
            };
            OSStatus fmtStatus = AudioObjectGetPropertyData(tapID, &fmtAddr, 0, NULL, &propSize, &asbd);
            uint32_t sampleRate = (fmtStatus == noErr && asbd.mSampleRate > 0) ? (uint32_t)asbd.mSampleRate : 48000;
            uint32_t channels = (fmtStatus == noErr && asbd.mChannelsPerFrame > 0) ? (uint32_t)asbd.mChannelsPerFrame : 2;

            NSString *aggUID = [NSString stringWithFormat:@"com.netvoice.tap.%@", [NSUUID UUID].UUIDString];
            NSDictionary *aggDesc = @{
                @kAudioAggregateDeviceNameKey: @"NetVoice System Audio Tap",
                @kAudioAggregateDeviceUIDKey: aggUID,
                @kAudioAggregateDeviceIsPrivateKey: @YES,
                @kAudioAggregateDeviceIsStackedKey: @NO,
                @kAudioAggregateDeviceTapAutoStartKey: @YES,
                @kAudioAggregateDeviceTapListKey: @[
                    @{
                        @kAudioSubTapUIDKey: tapDesc.UUID.UUIDString,
                        @kAudioSubTapDriftCompensationKey: @YES
                    }
                ]
            };

            AudioDeviceID aggDeviceID = kAudioObjectUnknown;
            status = AudioHardwareCreateAggregateDevice((__bridge CFDictionaryRef)aggDesc, &aggDeviceID);
            if (status != noErr || aggDeviceID == kAudioObjectUnknown) {
                AudioHardwareDestroyProcessTap(tapID);
                if (out_status) *out_status = (int32_t)status;
                return NULL;
            }

            // Request small IO buffer (128 frames) for low latency
            UInt32 bufFrames = 128;
            AudioObjectPropertyAddress bufAddr = {
                kAudioDevicePropertyBufferFrameSize,
                kAudioObjectPropertyScopeGlobal,
                kAudioObjectPropertyElementMain
            };
            AudioObjectSetPropertyData(aggDeviceID, &bufAddr, 0, NULL, sizeof(bufFrames), &bufFrames);

            nv_macos_tap_t *ctx = (nv_macos_tap_t *)calloc(1, sizeof(nv_macos_tap_t));
            ctx->tap_id = tapID;
            ctx->agg_device_id = aggDeviceID;
            ctx->sample_rate = sampleRate;
            ctx->channels = channels;
            ctx->callback = callback;
            ctx->userdata = userdata;

            AudioDeviceIOProcID ioProcID = NULL;
            status = AudioDeviceCreateIOProcIDWithBlock(
                &ioProcID,
                aggDeviceID,
                NULL,
                ^(const AudioTimeStamp * _Nonnull inNow,
                  const AudioBufferList * _Nonnull inInputData,
                  const AudioTimeStamp * _Nonnull inInputTime,
                  AudioBufferList * _Nonnull outOutputData,
                  const AudioTimeStamp * _Nonnull inOutputTime) {
                    (void)inNow; (void)inInputTime; (void)outOutputData; (void)inOutputTime;
                    if (!inInputData || inInputData->mNumberBuffers == 0 || !ctx->callback) {
                        return;
                    }
                    if (inInputData->mNumberBuffers == 1) {
                        const AudioBuffer buf = inInputData->mBuffers[0];
                        if (buf.mData && buf.mDataByteSize > 0) {
                            uint32_t sampleCount = buf.mDataByteSize / sizeof(float);
                            uint32_t ch = buf.mNumberChannels > 0 ? buf.mNumberChannels : ctx->channels;
                            ctx->callback((const float *)buf.mData, sampleCount, ctx->sample_rate, ch, ctx->userdata);
                        }
                    } else if (inInputData->mNumberBuffers >= 2) {
                        // Non-interleaved stereo: interleave on stack for small buffers
                        const AudioBuffer bL = inInputData->mBuffers[0];
                        const AudioBuffer bR = inInputData->mBuffers[1];
                        uint32_t frames = bL.mDataByteSize / sizeof(float);
                        if (frames > 0 && bL.mData && bR.mData) {
                            float stackBuf[2048];
                            uint32_t maxFrames = 1024;
                            const float *pL = (const float *)bL.mData;
                            const float *pR = (const float *)bR.mData;
                            uint32_t offset = 0;
                            while (offset < frames) {
                                uint32_t n = frames - offset;
                                if (n > maxFrames) n = maxFrames;
                                for (uint32_t i = 0; i < n; i++) {
                                    stackBuf[i * 2] = pL[offset + i];
                                    stackBuf[i * 2 + 1] = pR[offset + i];
                                }
                                ctx->callback(stackBuf, n * 2, ctx->sample_rate, 2, ctx->userdata);
                                offset += n;
                            }
                        }
                    }
                }
            );

            if (status != noErr || !ioProcID) {
                AudioHardwareDestroyAggregateDevice(aggDeviceID);
                AudioHardwareDestroyProcessTap(tapID);
                free(ctx);
                if (out_status) *out_status = (int32_t)status;
                return NULL;
            }

            ctx->io_proc_id = ioProcID;
            status = AudioDeviceStart(aggDeviceID, ioProcID);
            if (status != noErr) {
                AudioDeviceDestroyIOProcID(aggDeviceID, ioProcID);
                AudioHardwareDestroyAggregateDevice(aggDeviceID);
                AudioHardwareDestroyProcessTap(tapID);
                free(ctx);
                if (out_status) *out_status = (int32_t)status;
                return NULL;
            }

            return ctx;
        }
    } else {
        if (out_status) *out_status = -1;
        return NULL;
    }
}

void nv_macos_tap_stop(nv_macos_tap_t *ctx) {
    if (!ctx) return;
    if (@available(macOS 14.2, *)) {
        if (ctx->io_proc_id) {
            AudioDeviceStop(ctx->agg_device_id, ctx->io_proc_id);
            AudioDeviceDestroyIOProcID(ctx->agg_device_id, ctx->io_proc_id);
        }
        if (ctx->agg_device_id != kAudioObjectUnknown) {
            AudioHardwareDestroyAggregateDevice(ctx->agg_device_id);
        }
        if (ctx->tap_id != kAudioObjectUnknown) {
            AudioHardwareDestroyProcessTap(ctx->tap_id);
        }
    }
    free(ctx);
}
