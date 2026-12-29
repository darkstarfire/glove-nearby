// Video, one frame at a time: each picture goes in and its data comes out before the next one.
// The video card does the work: NVENC and NVDEC on NVIDIA, VA-API on AMD and Intel.
#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext.h>
#include <libavutil/opt.h>
#include <libavutil/pixdesc.h>
#include <string.h>

typedef struct {
    AVCodecContext *c;
    AVBufferRef *pool; // the pictures in the card (VA-API)
    AVFrame *soft;
    AVPacket *p;
    int64_t n;
} Enc;

typedef struct {
    AVCodecContext *c;
    enum AVPixelFormat want;
    AVFrame *got, *soft;
    AVPacket *p;
} Dec;

void gv_quiet(void) { av_log_set_level(AV_LOG_QUIET); }

void gv_enc_close(Enc *e) {
    if (!e) return;
    avcodec_free_context(&e->c);
    av_buffer_unref(&e->pool);
    av_frame_free(&e->soft);
    av_packet_free(&e->p);
    av_free(e);
}

static int enc_open(Enc *e, const char *name, const char *node, int w, int h, int fps, int64_t rate) {
    const AVCodec *k = avcodec_find_encoder_by_name(name);
    if (!k) return AVERROR_ENCODER_NOT_FOUND;
    int va = strstr(name, "_vaapi") != NULL, r;
    if (!(e->c = avcodec_alloc_context3(k)) || !(e->soft = av_frame_alloc()) || !(e->p = av_packet_alloc())) return AVERROR(ENOMEM);
    AVCodecContext *c = e->c;
    c->width = w;
    c->height = h;
    c->time_base = (AVRational){1, fps};
    c->framerate = (AVRational){fps, 1};
    c->pix_fmt = va ? AV_PIX_FMT_VAAPI : AV_PIX_FMT_NV12;
    c->bit_rate = c->rc_max_rate = rate;
    c->rc_buffer_size = (int)FFMIN(rate / 20, INT32_MAX); // 50 ms: no frame takes much longer than the others
    c->gop_size = INT32_MAX / 2;                           // a whole picture only when asked for
    c->max_b_frames = 0;
    c->color_range = AVCOL_RANGE_MPEG;
    c->colorspace = AVCOL_SPC_SMPTE170M; // BT.601, as the pictures of Glove (nv12.rs)
    c->color_primaries = AVCOL_PRI_BT709;
    c->color_trc = AVCOL_TRC_BT709;
    if (va) {
        AVBufferRef *dev = NULL;
        if ((r = av_hwdevice_ctx_create(&dev, AV_HWDEVICE_TYPE_VAAPI, node, NULL, 0)) < 0) return r;
        e->pool = av_hwframe_ctx_alloc(dev);
        av_buffer_unref(&dev);
        if (!e->pool) return AVERROR(ENOMEM);
        AVHWFramesContext *f = (AVHWFramesContext *)e->pool->data;
        f->format = AV_PIX_FMT_VAAPI;
        f->sw_format = AV_PIX_FMT_NV12;
        f->width = w;
        f->height = h;
        f->initial_pool_size = 4;
        if ((r = av_hwframe_ctx_init(e->pool)) < 0) return r;
        if (!(c->hw_frames_ctx = av_buffer_ref(e->pool))) return AVERROR(ENOMEM);
        av_opt_set_int(c->priv_data, "async_depth", 1, 0);
    } else {
        av_opt_set(c->priv_data, "preset", "p2", 0);
        av_opt_set(c->priv_data, "tune", "ull", 0);
        av_opt_set(c->priv_data, "rc", "cbr", 0);
        av_opt_set_int(c->priv_data, "delay", 0, 0);
        av_opt_set_int(c->priv_data, "zerolatency", 1, 0);
        av_opt_set_int(c->priv_data, "forced-idr", 1, 0);
    }
    if ((r = avcodec_open2(c, k, NULL)) < 0) return r;
    e->soft->format = AV_PIX_FMT_NV12;
    e->soft->width = w;
    e->soft->height = h;
    return av_frame_get_buffer(e->soft, 0);
}

Enc *gv_enc_open(const char *name, const char *node, int w, int h, int fps, int64_t rate, int *why) {
    Enc *e = av_mallocz(sizeof *e);
    *why = e ? enc_open(e, name, node, w, h, fps, rate) : AVERROR(ENOMEM);
    if (*why < 0) {
        gv_enc_close(e);
        return NULL;
    }
    return e;
}

static void fill(AVFrame *f, const uint8_t *y, const uint8_t *uv, int w, int h) {
    for (int i = 0; i < h; i++) memcpy(f->data[0] + (ptrdiff_t)i * f->linesize[0], y + (ptrdiff_t)i * w, w);
    for (int i = 0; i < h / 2; i++) memcpy(f->data[1] + (ptrdiff_t)i * f->linesize[1], uv + (ptrdiff_t)i * w, w);
}

// `y` and `uv`: NV12 with `w` bytes in each line. The data is good until the next call.
// 1: there is data; 0: none for this one; below 0: failed.
int gv_enc_frame(Enc *e, const uint8_t *y, const uint8_t *uv, int whole, const uint8_t **data, size_t *len) {
    AVCodecContext *c = e->c;
    int r;
    av_packet_unref(e->p);
    AVFrame *f = e->soft, *hard = NULL;
    if (e->pool) {
        // Straight to the memory of the card; where it cannot be, by one copy more.
        AVFrame *seen = av_frame_alloc();
        r = seen && (hard = av_frame_alloc()) ? av_hwframe_get_buffer(e->pool, hard, 0) : AVERROR(ENOMEM);
        if (r >= 0) {
            seen->format = AV_PIX_FMT_NV12;
            if (av_hwframe_map(seen, hard, AV_HWFRAME_MAP_WRITE | AV_HWFRAME_MAP_OVERWRITE) >= 0) {
                fill(seen, y, uv, c->width, c->height);
            } else if ((r = av_frame_make_writable(e->soft)) >= 0) {
                fill(e->soft, y, uv, c->width, c->height);
                r = av_hwframe_transfer_data(hard, e->soft, 0);
            }
        }
        av_frame_free(&seen);
        if (r < 0) {
            av_frame_free(&hard);
            return r;
        }
        f = hard;
    } else {
        if ((r = av_frame_make_writable(e->soft)) < 0) return r;
        fill(e->soft, y, uv, c->width, c->height);
    }
    f->pts = e->n++;
    f->pict_type = whole ? AV_PICTURE_TYPE_I : AV_PICTURE_TYPE_NONE;
    r = avcodec_send_frame(c, f);
    av_frame_free(&hard);
    if (r < 0) return r;
    r = avcodec_receive_packet(c, e->p);
    if (r == AVERROR(EAGAIN)) return 0;
    if (r < 0) return r;
    *data = e->p->data;
    *len = e->p->size;
    return 1;
}

static enum AVPixelFormat pick(AVCodecContext *c, const enum AVPixelFormat *f) {
    // Only the card: the processor would not keep up, and would get hot trying.
    for (; *f != AV_PIX_FMT_NONE; f++)
        if (*f == ((Dec *)c->opaque)->want) return *f;
    return AV_PIX_FMT_NONE;
}

void gv_dec_close(Dec *d) {
    if (!d) return;
    avcodec_free_context(&d->c);
    av_frame_free(&d->got);
    av_frame_free(&d->soft);
    av_packet_free(&d->p);
    av_free(d);
}

static int dec_open(Dec *d, int hevc, int cuda, const char *node) {
    // By its name: the first decoder of a kind may be one without the card.
    const AVCodec *k = avcodec_find_decoder_by_name(hevc ? "hevc" : "h264");
    if (!k) return AVERROR_DECODER_NOT_FOUND;
    int r;
    if (!(d->c = avcodec_alloc_context3(k)) || !(d->got = av_frame_alloc()) || !(d->soft = av_frame_alloc()) || !(d->p = av_packet_alloc())) return AVERROR(ENOMEM);
    d->want = cuda ? AV_PIX_FMT_CUDA : AV_PIX_FMT_VAAPI;
    d->c->opaque = d;
    d->c->get_format = pick;
    d->c->thread_count = 1;
    d->c->flags |= AV_CODEC_FLAG_LOW_DELAY;
    if ((r = av_hwdevice_ctx_create(&d->c->hw_device_ctx, cuda ? AV_HWDEVICE_TYPE_CUDA : AV_HWDEVICE_TYPE_VAAPI, cuda ? NULL : node, NULL, 0)) < 0) return r;
    return avcodec_open2(d->c, k, NULL);
}

Dec *gv_dec_open(int hevc, int cuda, const char *node, int *why) {
    Dec *d = av_mallocz(sizeof *d);
    *why = d ? dec_open(d, hevc, cuda, node) : AVERROR(ENOMEM);
    if (*why < 0) {
        gv_dec_close(d);
        return NULL;
    }
    return d;
}

typedef struct {
    const uint8_t *y, *uv;
    int y_line, uv_line, w, h;
} Shown;

// The picture is good until the next call. As in gv_enc_frame.
int gv_dec_frame(Dec *d, const uint8_t *data, size_t len, Shown *s) {
    int r;
    if (len == 0 || len > INT32_MAX - AV_INPUT_BUFFER_PADDING_SIZE) return AVERROR_INVALIDDATA;
    av_packet_unref(d->p);
    if ((r = av_new_packet(d->p, (int)len)) < 0) return r; // with the zeros it wants at the end
    memcpy(d->p->data, data, len);
    if ((r = avcodec_send_packet(d->c, d->p)) < 0) return r;
    r = avcodec_receive_frame(d->c, d->got);
    if (r == AVERROR(EAGAIN)) return 0;
    if (r < 0) return r;
    av_frame_unref(d->soft);
    d->soft->format = AV_PIX_FMT_NV12;
    if ((r = av_hwframe_transfer_data(d->soft, d->got, 0)) < 0) return r;
    // The card works in whole blocks; what is to be shown is what the video says.
    *s = (Shown){d->soft->data[0], d->soft->data[1], d->soft->linesize[0], d->soft->linesize[1], FFMIN(d->got->width, d->soft->width), FFMIN(d->got->height, d->soft->height)};
    av_frame_unref(d->got);
    return 1;
}

void gv_why(int r, char *out, size_t len) { av_strerror(r, out, len); }
