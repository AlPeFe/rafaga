#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <libraw.h>

typedef struct {
    uint8_t *rgba;
    uint32_t width;
    uint32_t height;
    int32_t  error;
} RafRawResult;

/*
 * Thread-safe, read-only decode of a RAW file using libraw_r.
 * quality_mode:
 *   0 = fast half-size real RAW (~10 MP on a 40 MP X-Trans sensor, ~100 ms)
 *   1 = full-resolution fast linear RAW (~40 MP, ~420 ms)
 */
RafRawResult rafaga_decode_raw(const char *path, int32_t quality_mode) {
    RafRawResult out = { NULL, 0, 0, -1 };
    if (!path) {
        return out;
    }

    libraw_data_t *lr = libraw_init(0);
    if (!lr) {
        out.error = -2;
        return out;
    }

    lr->params.use_camera_wb = 1;
    lr->params.output_bps = 8;
    lr->params.output_color = 1;      /* sRGB neutral, no camera film simulation */
    lr->params.no_auto_bright = 0;    /* compensates Fujifilm DR200/DR400 underexposure */
    lr->params.auto_bright_thr = 0.005f;
    lr->params.user_flip = -1;        /* respect RAW orientation metadata */

    if (quality_mode == 0) {
        lr->params.half_size = 1;
        lr->params.user_qual = 0;
    } else {
        lr->params.half_size = 0;
        lr->params.user_qual = 0;     /* fast linear demosaic: ~4.5x faster than AHD/DHT */
    }

    int rc = libraw_open_file(lr, path);
    if (rc != 0) {
        out.error = rc;
        libraw_close(lr);
        return out;
    }

    rc = libraw_unpack(lr);
    if (rc != 0) {
        out.error = rc;
        libraw_close(lr);
        return out;
    }

    rc = libraw_dcraw_process(lr);
    if (rc != 0) {
        out.error = rc;
        libraw_close(lr);
        return out;
    }

    int err = 0;
    libraw_processed_image_t *img = libraw_dcraw_make_mem_image(lr, &err);
    if (!img) {
        out.error = err ? err : -3;
        libraw_close(lr);
        return out;
    }

    if (img->type != LIBRAW_IMAGE_BITMAP || img->bits != 8 || (img->colors != 3 && img->colors != 1)) {
        libraw_dcraw_clear_mem(img);
        libraw_close(lr);
        out.error = -4;
        return out;
    }

    size_t w = (size_t)img->width;
    size_t h = (size_t)img->height;
    size_t pixels = w * h;
    if (w == 0 || h == 0 || pixels > (size_t)120000000) {
        libraw_dcraw_clear_mem(img);
        libraw_close(lr);
        out.error = -5;
        return out;
    }

    uint8_t *rgba = (uint8_t *)malloc(pixels * 4);
    if (!rgba) {
        libraw_dcraw_clear_mem(img);
        libraw_close(lr);
        out.error = -6;
        return out;
    }

    const uint8_t *src = img->data;
    if (img->colors == 3) {
        for (size_t i = 0; i < pixels; i++) {
            size_t s = i * 3;
            size_t d = i * 4;
            rgba[d + 0] = src[s + 0];
            rgba[d + 1] = src[s + 1];
            rgba[d + 2] = src[s + 2];
            rgba[d + 3] = 255;
        }
    } else {
        for (size_t i = 0; i < pixels; i++) {
            uint8_t v = src[i];
            size_t d = i * 4;
            rgba[d + 0] = v;
            rgba[d + 1] = v;
            rgba[d + 2] = v;
            rgba[d + 3] = 255;
        }
    }

    out.rgba = rgba;
    out.width = (uint32_t)w;
    out.height = (uint32_t)h;
    out.error = 0;

    libraw_dcraw_clear_mem(img);
    libraw_close(lr);
    return out;
}

void rafaga_free_raw(RafRawResult res) {
    if (res.rgba) {
        free(res.rgba);
    }
}
