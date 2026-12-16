#include <ace/xcomponent/native_interface_xcomponent.h>
#include <hilog/log.h>
#include <multimedia/player_framework/native_avbuffer.h>
#include <multimedia/player_framework/native_avcodec_audiocodec.h>
#include <multimedia/player_framework/native_avcodec_base.h>
#include <multimedia/player_framework/native_avcodec_videodecoder.h>
#include <multimedia/player_framework/native_averrors.h>
#include <multimedia/player_framework/native_avformat.h>
#include <napi/native_api.h>
#include <native_window/external_window.h>
#include <ohaudio/native_audiorenderer.h>
#include <ohaudio/native_audiostream_base.h>
#include <ohaudio/native_audiostreambuilder.h>

#include <algorithm>
#include <atomic>
#include <condition_variable>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <deque>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <unordered_map>
#include <utility>
#include <vector>

#include "openuu_core.h"

#undef LOG_DOMAIN
#undef LOG_TAG
#define LOG_DOMAIN 0x3200
#define LOG_TAG "OpenUUOhos"

#define OLOGI(fmt, ...) OH_LOG_Print(LOG_APP, LOG_INFO, LOG_DOMAIN, LOG_TAG, fmt, ##__VA_ARGS__)
#define OLOGW(fmt, ...) OH_LOG_Print(LOG_APP, LOG_WARN, LOG_DOMAIN, LOG_TAG, fmt, ##__VA_ARGS__)
#define OLOGE(fmt, ...) OH_LOG_Print(LOG_APP, LOG_ERROR, LOG_DOMAIN, LOG_TAG, fmt, ##__VA_ARGS__)

namespace {

constexpr uint8_t VIDEO_CODEC_H264 = 1;
constexpr uint8_t VIDEO_CODEC_HEVC = 2;
constexpr uint8_t VIDEO_FLAG_KEYFRAME = 0x01;
constexpr uint8_t VIDEO_FLAG_CONFIG = 0x02;

constexpr uint8_t AUDIO_CODEC_PCM_S16LE = 1;
constexpr uint8_t AUDIO_CODEC_OPUS = 2;
constexpr uint8_t AUDIO_CODEC_AAC_LC = 3;
constexpr uint8_t AUDIO_FLAG_CONFIG = 0x02;

struct JsEventPayload {
    std::string kind;
    std::string data;
};

std::mutex g_tsfn_mu;
napi_threadsafe_function g_tsfn = nullptr;

std::mutex g_rt_mu;
OpenUURuntime *g_rt = nullptr;

void CallJsEvent(napi_env env, napi_value js_cb, void * /*context*/, void *data) {
    std::unique_ptr<JsEventPayload> msg(static_cast<JsEventPayload *>(data));
    if (!env || !js_cb || !msg) {
        return;
    }
    napi_value undefined = nullptr;
    napi_get_undefined(env, &undefined);

    napi_value argv[2] = {nullptr, nullptr};
    napi_create_string_utf8(env, msg->kind.c_str(), msg->kind.size(), &argv[0]);
    napi_create_string_utf8(env, msg->data.c_str(), msg->data.size(), &argv[1]);
    napi_value result = nullptr;
    napi_call_function(env, undefined, js_cb, 2, argv, &result);
}

void EmitEvent(const std::string &kind, const std::string &payload) {
    std::lock_guard<std::mutex> lock(g_tsfn_mu);
    if (!g_tsfn) {
        return;
    }
    auto *msg = new JsEventPayload{kind, payload};
    napi_status st = napi_call_threadsafe_function(g_tsfn, msg, napi_tsfn_nonblocking);
    if (st != napi_ok) {
        delete msg;
    }
}

std::string TakeRustString(char *ptr) {
    if (!ptr) {
        return {};
    }
    std::string out(ptr);
    openuu_free_string(ptr);
    return out;
}

std::string NapiGetString(napi_env env, napi_value val) {
    size_t len = 0;
    if (napi_get_value_string_utf8(env, val, nullptr, 0, &len) != napi_ok) {
        return {};
    }
    std::string out(len, '\0');
    size_t written = 0;
    napi_get_value_string_utf8(env, val, out.data(), len + 1, &written);
    out.resize(written);
    return out;
}

int32_t NapiGetInt32(napi_env env, napi_value val, int32_t fallback = 0) {
    int32_t out = fallback;
    napi_get_value_int32(env, val, &out);
    return out;
}

uint32_t NapiGetUint32(napi_env env, napi_value val, uint32_t fallback = 0) {
    uint32_t out = fallback;
    if (napi_get_value_uint32(env, val, &out) != napi_ok) {
        double d = 0.0;
        if (napi_get_value_double(env, val, &d) == napi_ok && d >= 0.0) {
            out = static_cast<uint32_t>(d);
        }
    }
    return out;
}

double NapiGetDouble(napi_env env, napi_value val, double fallback = 0.0) {
    double out = fallback;
    napi_get_value_double(env, val, &out);
    return out;
}

bool NapiGetBool(napi_env env, napi_value val, bool fallback = false) {
    bool out = fallback;
    napi_get_value_bool(env, val, &out);
    return out;
}

napi_value GetObjProp(napi_env env, napi_value obj, const char *key) {
    napi_value out = nullptr;
    napi_get_named_property(env, obj, key, &out);
    return out;
}

// ============================================================================
// Per-Window Hardware Video Decoder (OH_VideoDecoder + OHNativeWindow Surface)
// ============================================================================

struct EncodedVideoUnit {
    uint8_t codec = VIDEO_CODEC_H264;
    uint8_t flags = 0;
    uint64_t pts_us = 0;
    uint16_t reported_w = 0;
    uint16_t reported_h = 0;
    std::vector<uint8_t> bytes;
};

struct InputBufferSlot {
    uint32_t index = 0;
    OH_AVBuffer *buffer = nullptr;
};

class WindowVideoDecoder {
public:
    explicit WindowVideoDecoder(uint32_t window_id) : window_id_(window_id) {}

    ~WindowVideoDecoder() {
        TeardownCodec();
        ReleaseSurface();
    }

    bool AttachSurface(const std::string &surface_id_str) {
        uint64_t sid = std::strtoull(surface_id_str.c_str(), nullptr, 10);
        if (sid == 0) {
            OLOGE("Invalid surfaceId '%{public}s' for window %{public}u", surface_id_str.c_str(), window_id_);
            return false;
        }

        std::lock_guard<std::mutex> lifecycle_lock(lifecycle_mu_);
        if (surface_ != nullptr && surface_id_str_ == surface_id_str) {
            return true;
        }

        StopCodecLocked();
        ReleaseSurfaceLocked();

        OHNativeWindow *win = nullptr;
        int32_t rc = OH_NativeWindow_CreateNativeWindowFromSurfaceId(sid, &win);
        if (rc != 0 || win == nullptr) {
            OLOGE("OH_NativeWindow_CreateNativeWindowFromSurfaceId(%{public}s) failed rc=%{public}d",
                  surface_id_str.c_str(), rc);
            return false;
        }

        surface_ = win;
        surface_id_str_ = surface_id_str;
        decoded_frames_.store(0, std::memory_order_relaxed);

        if (active_codec_ != 0 && last_reported_w_ > 0 && last_reported_h_ > 0) {
            StartCodecLocked(active_codec_, last_reported_w_, last_reported_h_);
        }

        // Request an immediate fresh keyframe from Host whenever a window surface binds
        OpenUURuntime *rt = nullptr;
        {
            std::lock_guard<std::mutex> rl(g_rt_mu);
            rt = g_rt;
        }
        if (rt) {
            openuu_request_keyframe(rt, window_id_);
        }
        return true;
    }

    void DetachSurface(const std::string &surface_id_str) {
        std::lock_guard<std::mutex> lifecycle_lock(lifecycle_mu_);
        if (!surface_id_str.empty() && !surface_id_str_.empty() && surface_id_str != surface_id_str_) {
            return;
        }
        StopCodecLocked();
        ReleaseSurfaceLocked();
    }

    void PushPacket(uint8_t codec, uint8_t flags, uint64_t pts_us, uint16_t width, uint16_t height,
                    const uint8_t *data, size_t len) {
        if (!data || len == 0) {
            return;
        }

        received_packets_.fetch_add(1, std::memory_order_relaxed);
        received_bytes_.fetch_add(len, std::memory_order_relaxed);

        EncodedVideoUnit unit;
        unit.codec = codec;
        unit.flags = flags;
        unit.pts_us = pts_us;
        unit.reported_w = width;
        unit.reported_h = height;
        unit.bytes.assign(data, data + len);

        bool meta_changed = false;
        {
            std::lock_guard<std::mutex> lifecycle_lock(lifecycle_mu_);
            if ((flags & VIDEO_FLAG_CONFIG) != 0) {
                cached_config_ = unit;
                has_cached_config_ = true;
            } else if ((flags & VIDEO_FLAG_KEYFRAME) != 0) {
                cached_keyframe_ = unit;
                has_cached_keyframe_ = true;
            }

            if (width > 0 && height > 0 && (width != last_reported_w_ || height != last_reported_h_ || codec != active_codec_)) {
                meta_changed = true;
            }

            if (codec != active_codec_ && active_codec_ != 0) {
                StopCodecLocked();
                has_cached_keyframe_ = ((flags & VIDEO_FLAG_KEYFRAME) != 0);
            }
            active_codec_ = codec;
            if (width > 0) last_reported_w_ = width;
            if (height > 0) last_reported_h_ = height;

            if (surface_ != nullptr && decoder_ == nullptr && last_reported_w_ > 0 && last_reported_h_ > 0) {
                StartCodecLocked(active_codec_, last_reported_w_, last_reported_h_);
            }

            if (decoder_ != nullptr) {
                EnqueuePacketForFeeder(std::move(unit));
            }
        }

        if (meta_changed && width > 0 && height > 0) {
            EmitMetaEvent(codec, width, height);
        }
    }

    std::string StatsJson() const {
        char buf[256];
        const uint16_t rw = last_reported_w_;
        const uint16_t rh = last_reported_h_;
        std::snprintf(
            buf,
            sizeof(buf),
            "{\"window_id\":%u,\"codec\":%u,\"logical_w\":%u,\"logical_h\":%u,\"rx_packets\":%llu,\"decoded_frames\":%llu,\"surface\":%s,\"decoder\":%s,\"err\":\"%s\"}",
            window_id_,
            static_cast<unsigned>(active_codec_),
            static_cast<unsigned>(rw / 2),
            static_cast<unsigned>(rh / 2),
            static_cast<unsigned long long>(received_packets_.load(std::memory_order_relaxed)),
            static_cast<unsigned long long>(decoded_frames_.load(std::memory_order_relaxed)),
            surface_ != nullptr ? "true" : "false",
            decoder_ != nullptr ? "true" : "false",
            last_error_.c_str()
        );
        return std::string(buf);
    }

private:
    static void OnCodecError(OH_AVCodec * /*codec*/, int32_t errorCode, void *userData) {
        auto *self = static_cast<WindowVideoDecoder *>(userData);
        if (!self) return;
        OLOGW("OH_VideoDecoder error=%{public}d on window=%{public}u", errorCode, self->window_id_);
        self->codec_fault_.store(true, std::memory_order_relaxed);
    }

    static void OnStreamChanged(OH_AVCodec * /*codec*/, OH_AVFormat * /*format*/, void * /*userData*/) {}

    static void OnNeedInputBuffer(OH_AVCodec * /*codec*/, uint32_t index, OH_AVBuffer *buffer, void *userData) {
        auto *self = static_cast<WindowVideoDecoder *>(userData);
        if (!self || !self->running_.load(std::memory_order_acquire) || !buffer) {
            return;
        }
        {
            std::lock_guard<std::mutex> ql(self->queue_mu_);
            if (!self->running_.load(std::memory_order_relaxed)) {
                return;
            }
            self->free_inputs_.push_back(InputBufferSlot{index, buffer});
        }
        self->queue_cv_.notify_one();
    }

    static void OnNewOutputBuffer(OH_AVCodec *codec, uint32_t index, OH_AVBuffer * /*buffer*/, void *userData) {
        auto *self = static_cast<WindowVideoDecoder *>(userData);
        if (!self || !self->running_.load(std::memory_order_acquire) || !codec) {
            return;
        }
        if (OH_VideoDecoder_RenderOutputBuffer(codec, index) == AV_ERR_OK) {
            uint64_t count = self->decoded_frames_.fetch_add(1, std::memory_order_relaxed) + 1;
            if (count == 1) {
                self->EmitMetaEvent(self->active_codec_, self->last_reported_w_, self->last_reported_h_);
            }
        }
    }

    void EmitMetaEvent(uint8_t codec, uint16_t rw, uint16_t rh) {
        char buf[256];
        std::snprintf(
            buf,
            sizeof(buf),
            "{\"window_id\":%u,\"codec\":%u,\"logical_w\":%u,\"logical_h\":%u,\"reported_w\":%u,\"reported_h\":%u,\"decoded_frames\":%llu}",
            window_id_,
            static_cast<unsigned>(codec),
            static_cast<unsigned>(std::max<uint16_t>(1, rw / 2)),
            static_cast<unsigned>(std::max<uint16_t>(1, rh / 2)),
            static_cast<unsigned>(rw),
            static_cast<unsigned>(rh),
            static_cast<unsigned long long>(decoded_frames_.load(std::memory_order_relaxed))
        );
        EmitEvent("video_meta", buf);
    }

    void EnqueuePacketForFeeder(EncodedVideoUnit &&unit) {
        bool request_kf = false;
        {
            std::lock_guard<std::mutex> ql(queue_mu_);
            if (pending_packets_.size() >= 48) {
                // Congestion protection: drop queued delta frames until next keyframe
                pending_packets_.erase(
                    std::remove_if(pending_packets_.begin(), pending_packets_.end(),
                                   [](const EncodedVideoUnit &u) {
                                       return (u.flags & (VIDEO_FLAG_CONFIG | VIDEO_FLAG_KEYFRAME)) == 0;
                                   }),
                    pending_packets_.end());
                if (pending_packets_.size() >= 48) {
                    pending_packets_.pop_front();
                }
                request_kf = true;
            }
            pending_packets_.push_back(std::move(unit));
        }
        queue_cv_.notify_one();

        if (request_kf) {
            OpenUURuntime *rt = nullptr;
            {
                std::lock_guard<std::mutex> rl(g_rt_mu);
                rt = g_rt;
            }
            if (rt) {
                openuu_request_keyframe(rt, window_id_);
            }
        }
    }

    bool StartCodecLocked(uint8_t codec, uint16_t rw, uint16_t rh) {
        if (!surface_) return false;
        StopCodecLocked();

        const char *mime = (codec == VIDEO_CODEC_HEVC)
                               ? OH_AVCODEC_MIMETYPE_VIDEO_HEVC
                               : OH_AVCODEC_MIMETYPE_VIDEO_AVC;

        OH_AVCodec *dec = OH_VideoDecoder_CreateByMime(mime);
        if (!dec) {
            HandleCodecUnsupported(codec);
            return false;
        }

        int32_t init_w = std::max<int32_t>(128, (static_cast<int32_t>(rw) + 1) & ~1);
        int32_t init_h = std::max<int32_t>(128, (static_cast<int32_t>(rh) + 1) & ~1);

        OH_AVFormat *fmt = OH_AVFormat_Create();
        OH_AVFormat_SetIntValue(fmt, OH_MD_KEY_WIDTH, init_w);
        OH_AVFormat_SetIntValue(fmt, OH_MD_KEY_HEIGHT, init_h);
        OH_AVFormat_SetIntValue(fmt, OH_MD_KEY_PIXEL_FORMAT, AV_PIXEL_FORMAT_NV12);

        OH_AVErrCode err = OH_VideoDecoder_Configure(dec, fmt);
        OH_AVFormat_Destroy(fmt);
        if (err != AV_ERR_OK) {
            // Retry without explicit pixel format so Surface-mode decoder selects its native format
            OH_AVFormat *fmt2 = OH_AVFormat_Create();
            OH_AVFormat_SetIntValue(fmt2, OH_MD_KEY_WIDTH, init_w);
            OH_AVFormat_SetIntValue(fmt2, OH_MD_KEY_HEIGHT, init_h);
            err = OH_VideoDecoder_Configure(dec, fmt2);
            OH_AVFormat_Destroy(fmt2);
        }
        if (err != AV_ERR_OK) {
            last_error_ = "configure_err_" + std::to_string(err);
            OLOGE("OH_VideoDecoder_Configure failed err=%{public}d codec=%{public}u", err, codec);
            OH_VideoDecoder_Destroy(dec);
            HandleCodecUnsupported(codec);
            return false;
        }

        err = OH_VideoDecoder_SetSurface(dec, surface_);
        if (err != AV_ERR_OK) {
            last_error_ = "setsurface_err_" + std::to_string(err);
            OLOGE("OH_VideoDecoder_SetSurface failed err=%{public}d", err);
            OH_VideoDecoder_Destroy(dec);
            return false;
        }

        OH_AVCodecCallback cb{};
        cb.onError = &WindowVideoDecoder::OnCodecError;
        cb.onStreamChanged = &WindowVideoDecoder::OnStreamChanged;
        cb.onNeedInputBuffer = &WindowVideoDecoder::OnNeedInputBuffer;
        cb.onNewOutputBuffer = &WindowVideoDecoder::OnNewOutputBuffer;

        err = OH_VideoDecoder_RegisterCallback(dec, cb, this);
        if (err != AV_ERR_OK) {
            OLOGE("OH_VideoDecoder_RegisterCallback failed err=%{public}d", err);
            OH_VideoDecoder_Destroy(dec);
            return false;
        }

        err = OH_VideoDecoder_Prepare(dec);
        if (err != AV_ERR_OK) {
            OLOGE("OH_VideoDecoder_Prepare failed err=%{public}d", err);
            OH_VideoDecoder_Destroy(dec);
            return false;
        }

        {
            std::lock_guard<std::mutex> ql(queue_mu_);
            free_inputs_.clear();
            pending_packets_.clear();
            if (has_cached_config_ && cached_config_.codec == codec) {
                pending_packets_.push_back(cached_config_);
            }
            if (has_cached_keyframe_ && cached_keyframe_.codec == codec) {
                pending_packets_.push_back(cached_keyframe_);
            }
        }

        codec_fault_.store(false, std::memory_order_relaxed);
        running_.store(true, std::memory_order_release);
        decoder_ = dec;

        err = OH_VideoDecoder_Start(dec);
        if (err != AV_ERR_OK) {
            OLOGE("OH_VideoDecoder_Start failed err=%{public}d", err);
            running_.store(false, std::memory_order_release);
            decoder_ = nullptr;
            OH_VideoDecoder_Destroy(dec);
            HandleCodecUnsupported(codec);
            return false;
        }

        feeder_thread_ = std::thread(&WindowVideoDecoder::FeederLoop, this, dec);
        return true;
    }

    void HandleCodecUnsupported(uint8_t codec) {
        if (codec == VIDEO_CODEC_HEVC) {
            OLOGW("HEVC hardware decoder unavailable; requesting Host fallback to H.264");
            OpenUURuntime *rt = nullptr;
            {
                std::lock_guard<std::mutex> rl(g_rt_mu);
                rt = g_rt;
            }
            if (rt) {
                openuu_send_stream_quality(rt, 0, 0, 0, 0, false, true);
                openuu_request_keyframe(rt, window_id_);
            }
            EmitEvent("hevc_unsupported", "{}");
        }
    }

    void FeederLoop(OH_AVCodec *dec) {
        while (running_.load(std::memory_order_acquire)) {
            EncodedVideoUnit pkt;
            InputBufferSlot slot;
            {
                std::unique_lock<std::mutex> ql(queue_mu_);
                queue_cv_.wait(ql, [this]() {
                    return !running_.load(std::memory_order_relaxed) ||
                           (!pending_packets_.empty() && !free_inputs_.empty());
                });
                if (!running_.load(std::memory_order_relaxed)) {
                    break;
                }
                pkt = std::move(pending_packets_.front());
                pending_packets_.pop_front();
                slot = free_inputs_.front();
                free_inputs_.pop_front();
            }

            if (codec_fault_.load(std::memory_order_relaxed)) {
                OpenUURuntime *rt = nullptr;
                {
                    std::lock_guard<std::mutex> rl(g_rt_mu);
                    rt = g_rt;
                }
                if (rt) {
                    openuu_request_keyframe(rt, window_id_);
                }
                codec_fault_.store(false, std::memory_order_relaxed);
            }

            uint8_t *dst = OH_AVBuffer_GetAddr(slot.buffer);
            int32_t cap = OH_AVBuffer_GetCapacity(slot.buffer);
            if (!dst || cap <= 0 || static_cast<size_t>(cap) < pkt.bytes.size()) {
                OLOGW("Input AVBuffer capacity %{public}d < packet %{public}zu", cap, pkt.bytes.size());
                continue;
            }

            std::memcpy(dst, pkt.bytes.data(), pkt.bytes.size());

            OH_AVCodecBufferAttr attr{};
            attr.pts = static_cast<int64_t>(pkt.pts_us);
            attr.size = static_cast<int32_t>(pkt.bytes.size());
            attr.offset = 0;
            uint32_t av_flags = AVCODEC_BUFFER_FLAGS_NONE;
            if ((pkt.flags & VIDEO_FLAG_CONFIG) != 0) {
                av_flags |= AVCODEC_BUFFER_FLAGS_CODEC_DATA;
            }
            if ((pkt.flags & VIDEO_FLAG_KEYFRAME) != 0) {
                av_flags |= AVCODEC_BUFFER_FLAGS_SYNC_FRAME;
            }
            attr.flags = av_flags;

            if (OH_AVBuffer_SetBufferAttr(slot.buffer, &attr) == AV_ERR_OK) {
                OH_AVErrCode push_err = OH_VideoDecoder_PushInputBuffer(dec, slot.index);
                if (push_err != AV_ERR_OK) {
                    codec_fault_.store(true, std::memory_order_relaxed);
                }
            }
        }
    }

    void StopCodecLocked() {
        running_.store(false, std::memory_order_release);
        queue_cv_.notify_all();
        if (feeder_thread_.joinable()) {
            feeder_thread_.join();
        }
        if (decoder_) {
            OH_VideoDecoder_Stop(decoder_);
            OH_VideoDecoder_Destroy(decoder_);
            decoder_ = nullptr;
        }
        std::lock_guard<std::mutex> ql(queue_mu_);
        free_inputs_.clear();
        pending_packets_.clear();
    }

    void ReleaseSurfaceLocked() {
        if (surface_) {
            OH_NativeWindow_DestroyNativeWindow(surface_);
            surface_ = nullptr;
        }
        surface_id_str_.clear();
    }

    void TeardownCodec() {
        std::lock_guard<std::mutex> lifecycle_lock(lifecycle_mu_);
        StopCodecLocked();
    }

    void ReleaseSurface() {
        std::lock_guard<std::mutex> lifecycle_lock(lifecycle_mu_);
        ReleaseSurfaceLocked();
    }

    uint32_t window_id_ = 0;
    mutable std::mutex lifecycle_mu_;
    OHNativeWindow *surface_ = nullptr;
    std::string surface_id_str_;
    std::string last_error_;
    OH_AVCodec *decoder_ = nullptr;

    uint8_t active_codec_ = 0;
    uint16_t last_reported_w_ = 0;
    uint16_t last_reported_h_ = 0;

    bool has_cached_config_ = false;
    EncodedVideoUnit cached_config_;
    bool has_cached_keyframe_ = false;
    EncodedVideoUnit cached_keyframe_;

    std::atomic<bool> running_{false};
    std::atomic<bool> codec_fault_{false};
    std::thread feeder_thread_;

    std::mutex queue_mu_;
    std::condition_variable queue_cv_;
    std::deque<InputBufferSlot> free_inputs_;
    std::deque<EncodedVideoUnit> pending_packets_;

    std::atomic<uint64_t> received_packets_{0};
    std::atomic<uint64_t> received_bytes_{0};
    std::atomic<uint64_t> decoded_frames_{0};
};

std::mutex g_decoders_mu;
std::unordered_map<uint32_t, std::shared_ptr<WindowVideoDecoder>> g_decoders;

std::shared_ptr<WindowVideoDecoder> GetOrCreateWindowDecoder(uint32_t window_id) {
    std::lock_guard<std::mutex> lock(g_decoders_mu);
    auto it = g_decoders.find(window_id);
    if (it != g_decoders.end()) {
        return it->second;
    }
    auto dec = std::make_shared<WindowVideoDecoder>(window_id);
    g_decoders[window_id] = dec;
    return dec;
}

void ClearAllWindowDecoders() {
    std::unordered_map<uint32_t, std::shared_ptr<WindowVideoDecoder>> old;
    {
        std::lock_guard<std::mutex> lock(g_decoders_mu);
        old.swap(g_decoders);
    }
    old.clear();
}

// ============================================================================
// Low-Latency Audio Stream Player (OHAudio + OH_AudioCodec AAC-LC / Opus / PCM)
// ============================================================================

class AudioStreamEngine {
public:
    AudioStreamEngine() = default;
    ~AudioStreamEngine() { StopAll(); }

    void SetMuted(bool muted) {
        muted_.store(muted, std::memory_order_relaxed);
        if (muted) {
            std::lock_guard<std::mutex> pl(pcm_mu_);
            pcm_ring_.clear();
        }
    }

    void PushPacket(uint8_t codec, uint8_t flags, uint8_t channels, uint32_t sample_rate,
                    uint64_t pts_us, const uint8_t *data, size_t len) {
        if (muted_.load(std::memory_order_relaxed) || !data || len == 0) {
            return;
        }
        const uint32_t sr = (sample_rate > 0) ? sample_rate : 48000;
        const uint8_t ch = std::clamp<uint8_t>(channels, 1, 2);

        {
            std::lock_guard<std::mutex> lock(engine_mu_);
            EnsureRendererLocked(sr, ch);

            if (codec == AUDIO_CODEC_PCM_S16LE) {
                if ((flags & AUDIO_FLAG_CONFIG) == 0) {
                    AppendPcmBytes(data, len);
                }
                return;
            }

            if (codec != AUDIO_CODEC_AAC_LC && codec != AUDIO_CODEC_OPUS) {
                return;
            }

            if (!adec_ || adec_codec_ != codec || adec_sr_ != sr || adec_ch_ != ch) {
                StartAudioDecoderLocked(codec, sr, ch, data, len);
            }

            if (adec_) {
                AudioPacket pkt;
                pkt.flags = flags;
                pkt.pts_us = pts_us;
                pkt.bytes.assign(data, data + len);
                {
                    std::lock_guard<std::mutex> ql(adec_q_mu_);
                    if (adec_packets_.size() >= 16) {
                        adec_packets_.pop_front();
                    }
                    adec_packets_.push_back(std::move(pkt));
                }
                adec_q_cv_.notify_one();
            }
        }
    }

    void StopAll() {
        std::lock_guard<std::mutex> lock(engine_mu_);
        StopAudioDecoderLocked();
        StopRendererLocked();
        std::lock_guard<std::mutex> pl(pcm_mu_);
        pcm_ring_.clear();
    }

private:
    struct AudioPacket {
        uint8_t flags = 0;
        uint64_t pts_us = 0;
        std::vector<uint8_t> bytes;
    };

    static OH_AudioData_Callback_Result OnWriteAudioData(OH_AudioRenderer * /*renderer*/, void *userData,
                                                         void *audioData, int32_t audioDataSize) {
        auto *self = static_cast<AudioStreamEngine *>(userData);
        if (!audioData || audioDataSize <= 0) {
            return AUDIO_DATA_CALLBACK_RESULT_VALID;
        }
        uint8_t *dst = static_cast<uint8_t *>(audioData);
        if (!self || self->muted_.load(std::memory_order_relaxed)) {
            std::memset(dst, 0, static_cast<size_t>(audioDataSize));
            return AUDIO_DATA_CALLBACK_RESULT_VALID;
        }

        std::lock_guard<std::mutex> pl(self->pcm_mu_);
        const size_t avail = self->pcm_ring_.size();
        const size_t want = static_cast<size_t>(audioDataSize);
        const size_t n = std::min(avail, want);
        for (size_t i = 0; i < n; ++i) {
            dst[i] = self->pcm_ring_.front();
            self->pcm_ring_.pop_front();
        }
        if (n < want) {
            std::memset(dst + n, 0, want - n);
        }
        return AUDIO_DATA_CALLBACK_RESULT_VALID;
    }

    void AppendPcmBytes(const uint8_t *data, size_t len) {
        if (!data || len == 0) return;
        std::lock_guard<std::mutex> pl(pcm_mu_);
        // Cap jitter buffer to ~220ms at 48kHz stereo S16LE (42,240 bytes)
        constexpr size_t kMaxRingBytes = 42240;
        if (pcm_ring_.size() + len > kMaxRingBytes) {
            const size_t drop = std::min(pcm_ring_.size(), (pcm_ring_.size() + len) - kMaxRingBytes);
            // Keep 4-byte stereo S16LE frame alignment
            const size_t aligned_drop = drop & ~static_cast<size_t>(3);
            for (size_t i = 0; i < aligned_drop && !pcm_ring_.empty(); ++i) {
                pcm_ring_.pop_front();
            }
        }
        pcm_ring_.insert(pcm_ring_.end(), data, data + len);
    }

    void EnsureRendererLocked(uint32_t sr, uint8_t ch) {
        if (renderer_ && renderer_sr_ == sr && renderer_ch_ == ch) {
            return;
        }
        StopRendererLocked();

        OH_AudioStreamBuilder *builder = nullptr;
        if (OH_AudioStreamBuilder_Create(&builder, AUDIOSTREAM_TYPE_RENDERER) != AUDIOSTREAM_SUCCESS || !builder) {
            return;
        }
        OH_AudioStreamBuilder_SetSamplingRate(builder, static_cast<int32_t>(sr));
        OH_AudioStreamBuilder_SetChannelCount(builder, static_cast<int32_t>(ch));
        OH_AudioStreamBuilder_SetSampleFormat(builder, AUDIOSTREAM_SAMPLE_S16LE);
        OH_AudioStreamBuilder_SetLatencyMode(builder, AUDIOSTREAM_LATENCY_MODE_FAST);
        OH_AudioStreamBuilder_SetRendererInfo(builder, AUDIOSTREAM_USAGE_MOVIE);
        OH_AudioStreamBuilder_SetRendererWriteDataCallback(builder, &AudioStreamEngine::OnWriteAudioData, this);

        OH_AudioRenderer *ren = nullptr;
        if (OH_AudioStreamBuilder_GenerateRenderer(builder, &ren) == AUDIOSTREAM_SUCCESS && ren != nullptr) {
            if (OH_AudioRenderer_Start(ren) == AUDIOSTREAM_SUCCESS) {
                renderer_ = ren;
                renderer_sr_ = sr;
                renderer_ch_ = ch;
            } else {
                OH_AudioRenderer_Release(ren);
            }
        }
        OH_AudioStreamBuilder_Destroy(builder);
    }

    void StopRendererLocked() {
        if (renderer_) {
            OH_AudioRenderer_Stop(renderer_);
            OH_AudioRenderer_Release(renderer_);
            renderer_ = nullptr;
        }
        renderer_sr_ = 0;
        renderer_ch_ = 0;
    }

    static void OnAudioDecError(OH_AVCodec * /*codec*/, int32_t errorCode, void * /*userData*/) {
        OLOGW("OH_AudioCodec decode error=%{public}d", errorCode);
    }

    static void OnAudioDecStreamChanged(OH_AVCodec * /*codec*/, OH_AVFormat * /*format*/, void * /*userData*/) {}

    static void OnAudioDecNeedInput(OH_AVCodec * /*codec*/, uint32_t index, OH_AVBuffer *buffer, void *userData) {
        auto *self = static_cast<AudioStreamEngine *>(userData);
        if (!self || !self->adec_running_.load(std::memory_order_acquire) || !buffer) {
            return;
        }
        {
            std::lock_guard<std::mutex> ql(self->adec_q_mu_);
            if (!self->adec_running_.load(std::memory_order_relaxed)) return;
            self->adec_inputs_.push_back(InputBufferSlot{index, buffer});
        }
        self->adec_q_cv_.notify_one();
    }

    static void OnAudioDecNewOutput(OH_AVCodec *codec, uint32_t index, OH_AVBuffer *buffer, void *userData) {
        auto *self = static_cast<AudioStreamEngine *>(userData);
        if (!self || !self->adec_running_.load(std::memory_order_acquire) || !codec || !buffer) {
            return;
        }
        OH_AVCodecBufferAttr attr{};
        if (OH_AVBuffer_GetBufferAttr(buffer, &attr) == AV_ERR_OK && attr.size > 0) {
            uint8_t *addr = OH_AVBuffer_GetAddr(buffer);
            int32_t cap = OH_AVBuffer_GetCapacity(buffer);
            if (addr && cap >= attr.offset + attr.size) {
                self->AppendPcmBytes(addr + attr.offset, static_cast<size_t>(attr.size));
            }
        }
        OH_AudioCodec_FreeOutputBuffer(codec, index);
    }

    void StartAudioDecoderLocked(uint8_t codec, uint32_t sr, uint8_t ch, const uint8_t *first_data, size_t first_len) {
        StopAudioDecoderLocked();

        const char *mime = (codec == AUDIO_CODEC_AAC_LC)
                               ? OH_AVCODEC_MIMETYPE_AUDIO_AAC
                               : OH_AVCODEC_MIMETYPE_AUDIO_OPUS;
        OH_AVCodec *dec = OH_AudioCodec_CreateByMime(mime, false);
        if (!dec) {
            OLOGW("OH_AudioCodec_CreateByMime failed for codec=%{public}u", codec);
            return;
        }

        OH_AVFormat *fmt = OH_AVFormat_Create();
        OH_AVFormat_SetIntValue(fmt, OH_MD_KEY_AUD_SAMPLE_RATE, static_cast<int32_t>(sr));
        OH_AVFormat_SetIntValue(fmt, OH_MD_KEY_AUD_CHANNEL_COUNT, static_cast<int32_t>(ch));
        OH_AVFormat_SetIntValue(fmt, OH_MD_KEY_AUDIO_SAMPLE_FORMAT, SAMPLE_S16LE);
        if (codec == AUDIO_CODEC_AAC_LC) {
            const bool is_adts = (first_len >= 2 && first_data[0] == 0xFF && (first_data[1] & 0xF0) == 0xF0);
            OH_AVFormat_SetIntValue(fmt, OH_MD_KEY_AAC_IS_ADTS, is_adts ? 1 : 0);
        }

        OH_AVErrCode err = OH_AudioCodec_Configure(dec, fmt);
        OH_AVFormat_Destroy(fmt);
        if (err != AV_ERR_OK) {
            OLOGW("OH_AudioCodec_Configure failed err=%{public}d", err);
            OH_AudioCodec_Destroy(dec);
            return;
        }

        OH_AVCodecCallback cb{};
        cb.onError = &AudioStreamEngine::OnAudioDecError;
        cb.onStreamChanged = &AudioStreamEngine::OnAudioDecStreamChanged;
        cb.onNeedInputBuffer = &AudioStreamEngine::OnAudioDecNeedInput;
        cb.onNewOutputBuffer = &AudioStreamEngine::OnAudioDecNewOutput;

        if (OH_AudioCodec_RegisterCallback(dec, cb, this) != AV_ERR_OK ||
            OH_AudioCodec_Prepare(dec) != AV_ERR_OK) {
            OH_AudioCodec_Destroy(dec);
            return;
        }

        {
            std::lock_guard<std::mutex> ql(adec_q_mu_);
            adec_inputs_.clear();
            adec_packets_.clear();
        }
        adec_running_.store(true, std::memory_order_release);
        if (OH_AudioCodec_Start(dec) != AV_ERR_OK) {
            adec_running_.store(false, std::memory_order_release);
            OH_AudioCodec_Destroy(dec);
            return;
        }

        adec_ = dec;
        adec_codec_ = codec;
        adec_sr_ = sr;
        adec_ch_ = ch;
        adec_feeder_ = std::thread(&AudioStreamEngine::AudioFeederLoop, this, dec);
    }

    void AudioFeederLoop(OH_AVCodec *dec) {
        while (adec_running_.load(std::memory_order_acquire)) {
            AudioPacket pkt;
            InputBufferSlot slot;
            {
                std::unique_lock<std::mutex> ql(adec_q_mu_);
                adec_q_cv_.wait(ql, [this]() {
                    return !adec_running_.load(std::memory_order_relaxed) ||
                           (!adec_packets_.empty() && !adec_inputs_.empty());
                });
                if (!adec_running_.load(std::memory_order_relaxed)) {
                    break;
                }
                pkt = std::move(adec_packets_.front());
                adec_packets_.pop_front();
                slot = adec_inputs_.front();
                adec_inputs_.pop_front();
            }

            uint8_t *dst = OH_AVBuffer_GetAddr(slot.buffer);
            int32_t cap = OH_AVBuffer_GetCapacity(slot.buffer);
            if (!dst || cap <= 0 || static_cast<size_t>(cap) < pkt.bytes.size()) {
                continue;
            }
            std::memcpy(dst, pkt.bytes.data(), pkt.bytes.size());

            OH_AVCodecBufferAttr attr{};
            attr.pts = static_cast<int64_t>(pkt.pts_us);
            attr.size = static_cast<int32_t>(pkt.bytes.size());
            attr.offset = 0;
            attr.flags = ((pkt.flags & AUDIO_FLAG_CONFIG) != 0)
                             ? AVCODEC_BUFFER_FLAGS_CODEC_DATA
                             : AVCODEC_BUFFER_FLAGS_NONE;
            if (OH_AVBuffer_SetBufferAttr(slot.buffer, &attr) == AV_ERR_OK) {
                OH_AudioCodec_PushInputBuffer(dec, slot.index);
            }
        }
    }

    void StopAudioDecoderLocked() {
        adec_running_.store(false, std::memory_order_release);
        adec_q_cv_.notify_all();
        if (adec_feeder_.joinable()) {
            adec_feeder_.join();
        }
        if (adec_) {
            OH_AudioCodec_Stop(adec_);
            OH_AudioCodec_Destroy(adec_);
            adec_ = nullptr;
        }
        adec_codec_ = 0;
        adec_sr_ = 0;
        adec_ch_ = 0;
        std::lock_guard<std::mutex> ql(adec_q_mu_);
        adec_inputs_.clear();
        adec_packets_.clear();
    }

    std::mutex engine_mu_;
    std::atomic<bool> muted_{false};

    OH_AudioRenderer *renderer_ = nullptr;
    uint32_t renderer_sr_ = 0;
    uint8_t renderer_ch_ = 0;

    std::mutex pcm_mu_;
    std::deque<uint8_t> pcm_ring_;

    OH_AVCodec *adec_ = nullptr;
    uint8_t adec_codec_ = 0;
    uint32_t adec_sr_ = 0;
    uint8_t adec_ch_ = 0;
    std::atomic<bool> adec_running_{false};
    std::thread adec_feeder_;
    std::mutex adec_q_mu_;
    std::condition_variable adec_q_cv_;
    std::deque<InputBufferSlot> adec_inputs_;
    std::deque<AudioPacket> adec_packets_;
};

AudioStreamEngine g_audio_engine;

// ============================================================================
// OpenUU Core C Callbacks -> Native Media + ArkTS Event Dispatch
// ============================================================================

void OnRustControl(void * /*user_ctx*/, const char *event_json) {
    if (!event_json) return;
    EmitEvent("control", event_json);
}

void OnRustStatus(void * /*user_ctx*/, const char *status) {
    if (!status) return;
    EmitEvent("status", status);
}

void OnRustVideo(void * /*user_ctx*/, uint8_t codec, uint8_t flags, uint32_t window_id,
                 uint64_t timestamp_us, uint16_t width, uint16_t height,
                 const uint8_t *data, size_t data_len) {
    if (!data || data_len == 0) return;
    auto dec = GetOrCreateWindowDecoder(window_id);
    dec->PushPacket(codec, flags, timestamp_us, width, height, data, data_len);
}

void OnRustAudio(void * /*user_ctx*/, uint8_t codec, uint8_t flags, uint8_t channels,
                 uint32_t sample_rate, uint64_t timestamp_us,
                 const uint8_t *data, size_t data_len) {
    if (!data || data_len == 0) return;
    g_audio_engine.PushPacket(codec, flags, channels, sample_rate, timestamp_us, data, data_len);
}

void OnRustProbeResult(void * /*user_ctx*/, const char *json) {
    EmitEvent("probe_result", json ? json : "[]");
}

void OnRustDiagProgress(void * /*user_ctx*/, const char *step) {
    if (step) {
        EmitEvent("diag_progress", step);
    }
}

void OnRustDiagResult(void * /*user_ctx*/, const char *json) {
    EmitEvent("diag_result", json ? json : "{}");
}

void OnRustUpdateResult(void * /*user_ctx*/, const char *json) {
    EmitEvent("update_result", json ? json : "{}");
}

// ============================================================================
// N-API Exported Functions
// ============================================================================

napi_value MakeBool(napi_env env, bool v) {
    napi_value out = nullptr;
    napi_get_boolean(env, v, &out);
    return out;
}

napi_value MakeInt32(napi_env env, int32_t v) {
    napi_value out = nullptr;
    napi_create_int32(env, v, &out);
    return out;
}

napi_value MakeString(napi_env env, const std::string &s) {
    napi_value out = nullptr;
    napi_create_string_utf8(env, s.c_str(), s.size(), &out);
    return out;
}

napi_value MakeUndefined(napi_env env) {
    napi_value out = nullptr;
    napi_get_undefined(env, &out);
    return out;
}

napi_value NapiInitRuntime(napi_env env, napi_callback_info info) {
    size_t argc = 3;
    napi_value argv[3] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);

    std::string config_dir = (argc > 0) ? NapiGetString(env, argv[0]) : "";
    std::string cache_dir = (argc > 1) ? NapiGetString(env, argv[1]) : "";
    std::string device_name = (argc > 2) ? NapiGetString(env, argv[2]) : "OpenUU-Harmony";

    openuu_set_app_dirs(
        config_dir.empty() ? nullptr : config_dir.c_str(),
        cache_dir.empty() ? nullptr : cache_dir.c_str()
    );

    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (g_rt != nullptr) {
        return MakeBool(env, true);
    }

    g_rt = openuu_runtime_create_with_dir(
        device_name.empty() ? nullptr : device_name.c_str(),
        config_dir.empty() ? nullptr : config_dir.c_str()
    );
    if (!g_rt) {
        OLOGE("openuu_runtime_create_with_dir failed");
        return MakeBool(env, false);
    }

    openuu_set_audio_callback(g_rt, &OnRustAudio, nullptr);
    OLOGI("OpenUURuntime initialized (configDir=%{public}s)", config_dir.c_str());
    return MakeBool(env, true);
}

napi_value NapiDestroyRuntime(napi_env env, napi_callback_info /*info*/) {
    ClearAllWindowDecoders();
    g_audio_engine.StopAll();
    {
        std::lock_guard<std::mutex> lock(g_rt_mu);
        if (g_rt) {
            openuu_set_audio_callback(g_rt, nullptr, nullptr);
            openuu_runtime_destroy(g_rt);
            g_rt = nullptr;
        }
    }
    return MakeUndefined(env);
}

napi_value NapiSetEventCallback(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value argv[1] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);

    std::lock_guard<std::mutex> lock(g_tsfn_mu);
    if (g_tsfn) {
        napi_release_threadsafe_function(g_tsfn, napi_tsfn_release);
        g_tsfn = nullptr;
    }
    if (argc >= 1) {
        napi_valuetype vt = napi_undefined;
        napi_typeof(env, argv[0], &vt);
        if (vt == napi_function) {
            napi_value res_name = nullptr;
            napi_create_string_utf8(env, "OpenUUEventCb", NAPI_AUTO_LENGTH, &res_name);
            napi_create_threadsafe_function(
                env,
                argv[0],
                nullptr,
                res_name,
                0,
                1,
                nullptr,
                nullptr,
                nullptr,
                &CallJsEvent,
                &g_tsfn
            );
        }
    }
    return MakeUndefined(env);
}

napi_value NapiGetCoreVersion(napi_env env, napi_callback_info /*info*/) {
    return MakeString(env, TakeRustString(openuu_get_core_version()));
}

napi_value NapiGetIdentityJson(napi_env env, napi_callback_info /*info*/) {
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeString(env, "{}");
    return MakeString(env, TakeRustString(openuu_get_identity_json(g_rt)));
}

napi_value NapiSetTailscaleMode(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value argv[1] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    int32_t mode = (argc > 0) ? NapiGetInt32(env, argv[0], 0) : 0;
    if (mode < 0 || mode > 2) {
        return MakeInt32(env, -1);
    }
    return MakeInt32(env, openuu_set_mobile_tailscale(static_cast<uint8_t>(mode)));
}

napi_value NapiSetWanConfigJson(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value argv[1] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    std::string json = (argc > 0) ? NapiGetString(env, argv[0]) : "{}";
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_set_wan_config_json(g_rt, json.c_str()));
}

napi_value NapiRemoveTrustedPeer(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value argv[1] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    std::string did = (argc > 0) ? NapiGetString(env, argv[0]) : "";
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_remove_trusted_peer(g_rt, did.c_str()));
}

napi_value NapiStartDiscovery(napi_env env, napi_callback_info /*info*/) {
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_start_discovery(g_rt));
}

napi_value NapiListPeersJson(napi_env env, napi_callback_info /*info*/) {
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeString(env, "[]");
    return MakeString(env, TakeRustString(openuu_list_peers_json(g_rt)));
}

napi_value NapiConnectSmart(napi_env env, napi_callback_info info) {
    size_t argc = 3;
    napi_value argv[3] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    std::string target = (argc > 0) ? NapiGetString(env, argv[0]) : "";
    uint16_t port = static_cast<uint16_t>((argc > 1) ? NapiGetUint32(env, argv[1], 39481) : 39481);
    std::string pin = (argc > 2) ? NapiGetString(env, argv[2]) : "";

    ClearAllWindowDecoders();

    OpenUURuntime *rt = nullptr;
    {
        std::lock_guard<std::mutex> lock(g_rt_mu);
        rt = g_rt;
    }
    if (!rt) return MakeInt32(env, -1);

    // Run blocking smart connect handshake on a detached worker so ArkUI main thread never stalls!
    std::thread([rt, target, port, pin]() {
        int32_t rc = openuu_connect_smart(
            rt,
            target.c_str(),
            port,
            pin.c_str(),
            &OnRustControl,
            &OnRustVideo,
            &OnRustStatus,
            nullptr
        );
        char buf[128];
        std::snprintf(buf, sizeof(buf), "{\"rc\":%d}", rc);
        EmitEvent("connect_result", buf);
    }).detach();

    return MakeInt32(env, 0);
}

napi_value NapiDisconnect(napi_env env, napi_callback_info /*info*/) {
    ClearAllWindowDecoders();
    g_audio_engine.StopAll();
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (g_rt) {
        openuu_disconnect(g_rt);
    }
    return MakeUndefined(env);
}

napi_value NapiNotifyNetworkChange(napi_env env, napi_callback_info /*info*/) {
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (g_rt) {
        openuu_notify_network_change(g_rt);
    }
    return MakeUndefined(env);
}

napi_value NapiProbeDevicesOnline(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value argv[1] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    std::string q = (argc > 0) ? NapiGetString(env, argv[0]) : "[]";
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_probe_devices_online(g_rt, q.c_str(), &OnRustProbeResult, nullptr));
}

napi_value NapiDiagnoseTarget(napi_env env, napi_callback_info info) {
    size_t argc = 3;
    napi_value argv[3] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    std::string target = (argc > 0) ? NapiGetString(env, argv[0]) : "";
    uint16_t port = static_cast<uint16_t>((argc > 1) ? NapiGetUint32(env, argv[1], 39481) : 39481);
    std::string pin = (argc > 2) ? NapiGetString(env, argv[2]) : "";
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_diagnose_target(
        g_rt, target.c_str(), port, pin.c_str(), &OnRustDiagProgress, &OnRustDiagResult, nullptr));
}

napi_value NapiDiagnoseActiveSession(napi_env env, napi_callback_info /*info*/) {
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_diagnose_active_session(g_rt, &OnRustDiagProgress, &OnRustDiagResult, nullptr));
}

napi_value NapiCancelDiagnosis(napi_env env, napi_callback_info /*info*/) {
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (g_rt) {
        openuu_cancel_diagnosis(g_rt);
    }
    return MakeUndefined(env);
}

napi_value NapiCheckUpdate(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value argv[1] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    std::string channel = (argc > 0) ? NapiGetString(env, argv[0]) : "stable";
    std::string ver = TakeRustString(openuu_get_core_version());
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_check_update_channel(
        g_rt, ver.c_str(), "ohos", "arm64", channel.c_str(), &OnRustUpdateResult, nullptr));
}

napi_value NapiRequestAppList(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value argv[1] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    bool include_installed = (argc > 0) ? NapiGetBool(env, argv[0], true) : true;
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_request_app_list_ex(g_rt, include_installed));
}

napi_value NapiStartRemoteSession(napi_env env, napi_callback_info info) {
    size_t argc = 2;
    napi_value argv[2] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    std::string bundle_id = (argc > 0) ? NapiGetString(env, argv[0]) : "";
    uint32_t wid = (argc > 1) ? NapiGetUint32(env, argv[1], 0) : 0;
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_start_remote_session(g_rt, bundle_id.c_str(), wid));
}

napi_value NapiStopRemoteSession(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value argv[1] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    uint32_t wid = (argc > 0) ? NapiGetUint32(env, argv[0], 0) : 0;
    {
        std::lock_guard<std::mutex> dl(g_decoders_mu);
        g_decoders.erase(wid);
    }
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_stop_remote_session(g_rt, wid));
}

napi_value NapiSendAppAction(napi_env env, napi_callback_info info) {
    size_t argc = 4;
    napi_value argv[4] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    int32_t action = (argc > 0) ? NapiGetInt32(env, argv[0], 0) : 0;
    std::string bundle_id = (argc > 1) ? NapiGetString(env, argv[1]) : "";
    uint32_t pid = (argc > 2) ? NapiGetUint32(env, argv[2], 0) : 0;
    uint32_t wid = (argc > 3) ? NapiGetUint32(env, argv[3], 0) : 0;
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_send_app_action(g_rt, action, bundle_id.c_str(), pid, wid));
}

napi_value NapiAttachWindowSurface(napi_env env, napi_callback_info info) {
    size_t argc = 2;
    napi_value argv[2] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    uint32_t wid = (argc > 0) ? NapiGetUint32(env, argv[0], 0) : 0;
    std::string sid = (argc > 1) ? NapiGetString(env, argv[1]) : "";
    if (sid.empty()) return MakeBool(env, false);
    auto dec = GetOrCreateWindowDecoder(wid);
    return MakeBool(env, dec->AttachSurface(sid));
}

napi_value NapiDetachWindowSurface(napi_env env, napi_callback_info info) {
    size_t argc = 2;
    napi_value argv[2] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    uint32_t wid = (argc > 0) ? NapiGetUint32(env, argv[0], 0) : 0;
    std::string sid = (argc > 1) ? NapiGetString(env, argv[1]) : "";
    std::shared_ptr<WindowVideoDecoder> dec;
    {
        std::lock_guard<std::mutex> lock(g_decoders_mu);
        auto it = g_decoders.find(wid);
        if (it != g_decoders.end()) dec = it->second;
    }
    if (dec) {
        dec->DetachSurface(sid);
    }
    return MakeUndefined(env);
}

napi_value NapiClearAllDecoders(napi_env env, napi_callback_info /*info*/) {
    ClearAllWindowDecoders();
    return MakeUndefined(env);
}

napi_value NapiGetVideoStatsJson(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value argv[1] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    uint32_t wid = (argc > 0) ? NapiGetUint32(env, argv[0], 0) : 0;
    std::shared_ptr<WindowVideoDecoder> dec;
    {
        std::lock_guard<std::mutex> lock(g_decoders_mu);
        auto it = g_decoders.find(wid);
        if (it != g_decoders.end()) dec = it->second;
    }
    if (!dec) return MakeString(env, "{}");
    return MakeString(env, dec->StatsJson());
}

napi_value NapiRequestKeyframe(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value argv[1] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    uint32_t wid = (argc > 0) ? NapiGetUint32(env, argv[0], 0) : 0;
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_request_keyframe(g_rt, wid));
}

napi_value NapiSendStreamQuality(napi_env env, napi_callback_info info) {
    size_t argc = 6;
    napi_value argv[6] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    uint32_t mode = (argc > 0) ? NapiGetUint32(env, argv[0], 0) : 0;
    uint32_t edge = (argc > 1) ? NapiGetUint32(env, argv[1], 0) : 0;
    uint32_t fps = (argc > 2) ? NapiGetUint32(env, argv[2], 0) : 0;
    uint32_t kbps = (argc > 3) ? NapiGetUint32(env, argv[3], 0) : 0;
    bool prefer_hevc = (argc > 4) ? NapiGetBool(env, argv[4], false) : false;
    bool hevc_unsup = (argc > 5) ? NapiGetBool(env, argv[5], false) : false;
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_send_stream_quality(g_rt, mode, edge, fps, kbps, prefer_hevc, hevc_unsup));
}

napi_value NapiSendAudioControl(napi_env env, napi_callback_info info) {
    size_t argc = 2;
    napi_value argv[2] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    bool enabled = (argc > 0) ? NapiGetBool(env, argv[0], true) : true;
    bool mute_host = (argc > 1) ? NapiGetBool(env, argv[1], false) : false;
    g_audio_engine.SetMuted(!enabled);
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_send_audio_control(g_rt, enabled, mute_host));
}

napi_value NapiSetLocalAudioMuted(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value argv[1] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    bool muted = (argc > 0) ? NapiGetBool(env, argv[0], false) : false;
    g_audio_engine.SetMuted(muted);
    return MakeUndefined(env);
}

napi_value NapiSendMouseEvent(napi_env env, napi_callback_info info) {
    size_t argc = 7;
    napi_value argv[7] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    uint32_t wid = (argc > 0) ? NapiGetUint32(env, argv[0], 0) : 0;
    float x = static_cast<float>((argc > 1) ? NapiGetDouble(env, argv[1], 0.0) : 0.0);
    float y = static_cast<float>((argc > 2) ? NapiGetDouble(env, argv[2], 0.0) : 0.0);
    uint8_t et = static_cast<uint8_t>((argc > 3) ? NapiGetUint32(env, argv[3], 0) : 0);
    uint32_t btn = (argc > 4) ? NapiGetUint32(env, argv[4], 0) : 0;
    uint32_t clicks = (argc > 5) ? NapiGetUint32(env, argv[5], 1) : 1;
    uint32_t mods = (argc > 6) ? NapiGetUint32(env, argv[6], 0) : 0;
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_send_mouse_event(g_rt, wid, x, y, et, btn, clicks, mods));
}

napi_value NapiSendScrollEventPhased(napi_env env, napi_callback_info info) {
    size_t argc = 9;
    napi_value argv[9] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    uint32_t wid = (argc > 0) ? NapiGetUint32(env, argv[0], 0) : 0;
    float x = static_cast<float>((argc > 1) ? NapiGetDouble(env, argv[1], 0.0) : 0.0);
    float y = static_cast<float>((argc > 2) ? NapiGetDouble(env, argv[2], 0.0) : 0.0);
    float dx = static_cast<float>((argc > 3) ? NapiGetDouble(env, argv[3], 0.0) : 0.0);
    float dy = static_cast<float>((argc > 4) ? NapiGetDouble(env, argv[4], 0.0) : 0.0);
    bool cont = (argc > 5) ? NapiGetBool(env, argv[5], true) : true;
    uint32_t mods = (argc > 6) ? NapiGetUint32(env, argv[6], 0) : 0;
    uint32_t sp = (argc > 7) ? NapiGetUint32(env, argv[7], 0) : 0;
    uint32_t mp = (argc > 8) ? NapiGetUint32(env, argv[8], 0) : 0;
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_send_scroll_event_phased(g_rt, wid, x, y, dx, dy, cont, mods, sp, mp));
}

napi_value NapiSendKeyEvent(napi_env env, napi_callback_info info) {
    size_t argc = 5;
    napi_value argv[5] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    uint32_t wid = (argc > 0) ? NapiGetUint32(env, argv[0], 0) : 0;
    uint32_t kc = (argc > 1) ? NapiGetUint32(env, argv[1], 0) : 0;
    bool down = (argc > 2) ? NapiGetBool(env, argv[2], true) : true;
    bool rep = (argc > 3) ? NapiGetBool(env, argv[3], false) : false;
    uint32_t mods = (argc > 4) ? NapiGetUint32(env, argv[4], 0) : 0;
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_send_key_event(g_rt, wid, kc, down, rep, mods));
}

napi_value NapiSendTextCommit(napi_env env, napi_callback_info info) {
    size_t argc = 2;
    napi_value argv[2] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    uint32_t wid = (argc > 0) ? NapiGetUint32(env, argv[0], 0) : 0;
    std::string text = (argc > 1) ? NapiGetString(env, argv[1]) : "";
    if (text.empty()) return MakeInt32(env, 0);
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_send_text_commit(g_rt, wid, text.c_str()));
}

napi_value NapiSendResizeWindow(napi_env env, napi_callback_info info) {
    size_t argc = 3;
    napi_value argv[3] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    uint32_t wid = (argc > 0) ? NapiGetUint32(env, argv[0], 0) : 0;
    float w = static_cast<float>((argc > 1) ? NapiGetDouble(env, argv[1], 0.0) : 0.0);
    float h = static_cast<float>((argc > 2) ? NapiGetDouble(env, argv[2], 0.0) : 0.0);
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_send_resize_window(g_rt, wid, w, h));
}

napi_value NapiSendMobileViewport(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value argv[1] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    if (argc < 1) return MakeInt32(env, -1);

    napi_value obj = argv[0];
    bool enabled = NapiGetBool(env, GetObjProp(env, obj, "enabled"), false);
    float cw = static_cast<float>(NapiGetDouble(env, GetObjProp(env, obj, "canvasWidthPt"), 390.0));
    float ch = static_cast<float>(NapiGetDouble(env, GetObjProp(env, obj, "canvasHeightPt"), 780.0));
    float dpr = static_cast<float>(NapiGetDouble(env, GetObjProp(env, obj, "devicePixelRatio"), 3.0));
    uint32_t base_w = NapiGetUint32(env, GetObjProp(env, obj, "preferredBaseWidth"), 720);
    std::string kind = NapiGetString(env, GetObjProp(env, obj, "deviceKind"));
    if (kind.empty()) kind = "phone";
    uint32_t target_wid = NapiGetUint32(env, GetObjProp(env, obj, "targetWindowId"), 0);
    int32_t zoom_delta = NapiGetInt32(env, GetObjProp(env, obj, "fontZoomDelta"), 0);
    bool has_zoom_ov = NapiGetBool(env, GetObjProp(env, obj, "hasDefaultZoomOverride"), false);
    int32_t zoom_steps = NapiGetInt32(env, GetObjProp(env, obj, "defaultZoomSteps"), 0);
    uint32_t overflow_pol = NapiGetUint32(env, GetObjProp(env, obj, "heightOverflowPolicy"), 0);
    bool defer_restore = NapiGetBool(env, GetObjProp(env, obj, "deferRestoreUntilDisconnect"), false);
    bool has_grace_ov = NapiGetBool(env, GetObjProp(env, obj, "hasDisconnectGraceOverride"), true);
    uint32_t grace_secs = NapiGetUint32(env, GetObjProp(env, obj, "disconnectGraceSecs"), 15);
    bool force_restore = NapiGetBool(env, GetObjProp(env, obj, "forceRestoreAll"), false);

    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_send_mobile_viewport(
        g_rt,
        enabled,
        cw,
        ch,
        dpr,
        base_w,
        kind.c_str(),
        target_wid,
        zoom_delta,
        has_zoom_ov,
        zoom_steps,
        overflow_pol,
        defer_restore,
        has_grace_ov,
        grace_secs,
        force_restore
    ));
}

napi_value NapiSendHostScreenPowerReq(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value argv[1] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    bool off = (argc > 0) ? NapiGetBool(env, argv[0], false) : false;
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_send_host_screen_power_req(g_rt, off));
}

napi_value NapiSendClipboardText(napi_env env, napi_callback_info info) {
    size_t argc = 2;
    napi_value argv[2] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    std::string hash = (argc > 0) ? NapiGetString(env, argv[0]) : "";
    std::string text = (argc > 1) ? NapiGetString(env, argv[1]) : "";
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_send_clipboard_text(g_rt, hash.c_str(), text.c_str()));
}

napi_value NapiSendClipboardImage(napi_env env, napi_callback_info info) {
    size_t argc = 3;
    napi_value argv[3] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    std::string hash = (argc > 0) ? NapiGetString(env, argv[0]) : "";
    std::string mime = (argc > 1) ? NapiGetString(env, argv[1]) : "image/png";
    if (argc < 3) return MakeInt32(env, -1);

    napi_typedarray_type arr_type = napi_uint8_array;
    size_t byte_len = 0;
    void *raw_data = nullptr;
    napi_value arraybuf = nullptr;
    size_t byte_offset = 0;
    if (napi_get_typedarray_info(env, argv[2], &arr_type, &byte_len, &raw_data, &arraybuf, &byte_offset) != napi_ok ||
        !raw_data || byte_len == 0) {
        return MakeInt32(env, -2);
    }

    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_send_clipboard_image(
        g_rt, hash.c_str(), mime.c_str(), static_cast<const uint8_t *>(raw_data), byte_len));
}

napi_value NapiSendFileBlob(napi_env env, napi_callback_info info) {
    size_t argc = 6;
    napi_value argv[6] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    uint32_t wid = (argc > 0) ? NapiGetUint32(env, argv[0], 0) : 0;
    float x = static_cast<float>((argc > 1) ? NapiGetDouble(env, argv[1], 100.0) : 100.0);
    float y = static_cast<float>((argc > 2) ? NapiGetDouble(env, argv[2], 100.0) : 100.0);
    std::string blob_id = (argc > 3) ? NapiGetString(env, argv[3]) : "";
    std::string filename = (argc > 4) ? NapiGetString(env, argv[4]) : "";
    std::string local_path = (argc > 5) ? NapiGetString(env, argv[5]) : "";
    std::lock_guard<std::mutex> lock(g_rt_mu);
    if (!g_rt) return MakeInt32(env, -1);
    return MakeInt32(env, openuu_send_file_blob(
        g_rt, wid, x, y, blob_id.c_str(), filename.c_str(), local_path.c_str()));
}

napi_value NapiCancelFileBlob(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value argv[1] = {};
    napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
    std::string blob_id = (argc > 0) ? NapiGetString(env, argv[0]) : "";
    return MakeInt32(env, openuu_cancel_file_blob(blob_id.c_str()));
}

napi_value InitModule(napi_env env, napi_value exports) {
    const napi_property_descriptor desc[] = {
        {"initRuntime", nullptr, NapiInitRuntime, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"destroyRuntime", nullptr, NapiDestroyRuntime, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"setEventCallback", nullptr, NapiSetEventCallback, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"getCoreVersion", nullptr, NapiGetCoreVersion, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"getIdentityJson", nullptr, NapiGetIdentityJson, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"setTailscaleMode", nullptr, NapiSetTailscaleMode, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"setWanConfigJson", nullptr, NapiSetWanConfigJson, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"removeTrustedPeer", nullptr, NapiRemoveTrustedPeer, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"startDiscovery", nullptr, NapiStartDiscovery, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"listPeersJson", nullptr, NapiListPeersJson, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"connectSmart", nullptr, NapiConnectSmart, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"disconnect", nullptr, NapiDisconnect, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"notifyNetworkChange", nullptr, NapiNotifyNetworkChange, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"probeDevicesOnline", nullptr, NapiProbeDevicesOnline, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"diagnoseTarget", nullptr, NapiDiagnoseTarget, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"diagnoseActiveSession", nullptr, NapiDiagnoseActiveSession, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"cancelDiagnosis", nullptr, NapiCancelDiagnosis, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"checkUpdate", nullptr, NapiCheckUpdate, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"requestAppList", nullptr, NapiRequestAppList, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"startRemoteSession", nullptr, NapiStartRemoteSession, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"stopRemoteSession", nullptr, NapiStopRemoteSession, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"sendAppAction", nullptr, NapiSendAppAction, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"attachWindowSurface", nullptr, NapiAttachWindowSurface, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"detachWindowSurface", nullptr, NapiDetachWindowSurface, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"clearAllDecoders", nullptr, NapiClearAllDecoders, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"getVideoStatsJson", nullptr, NapiGetVideoStatsJson, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"requestKeyframe", nullptr, NapiRequestKeyframe, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"sendStreamQuality", nullptr, NapiSendStreamQuality, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"sendAudioControl", nullptr, NapiSendAudioControl, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"setLocalAudioMuted", nullptr, NapiSetLocalAudioMuted, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"sendMouseEvent", nullptr, NapiSendMouseEvent, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"sendScrollEventPhased", nullptr, NapiSendScrollEventPhased, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"sendKeyEvent", nullptr, NapiSendKeyEvent, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"sendTextCommit", nullptr, NapiSendTextCommit, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"sendResizeWindow", nullptr, NapiSendResizeWindow, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"sendMobileViewport", nullptr, NapiSendMobileViewport, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"sendHostScreenPowerReq", nullptr, NapiSendHostScreenPowerReq, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"sendClipboardText", nullptr, NapiSendClipboardText, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"sendClipboardImage", nullptr, NapiSendClipboardImage, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"sendFileBlob", nullptr, NapiSendFileBlob, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"cancelFileBlob", nullptr, NapiCancelFileBlob, nullptr, nullptr, nullptr, napi_default, nullptr},
    };
    napi_define_properties(env, exports, sizeof(desc) / sizeof(desc[0]), desc);
    return exports;
}

napi_module g_openuu_module = {
    .nm_version = 1,
    .nm_flags = 0,
    .nm_filename = nullptr,
    .nm_register_func = InitModule,
    .nm_modname = "openuu_ohos",
    .nm_priv = nullptr,
    .reserved = {0},
};

} // namespace

extern "C" __attribute__((constructor)) void RegisterOpenUUOhosModule(void) {
    napi_module_register(&g_openuu_module);
}
