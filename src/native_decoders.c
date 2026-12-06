#include <setjmp.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <jpeglib.h>
#include <libraw.h>

/*
 * Callback provided by Rust that allocates/resizes a Vec<egui::Color32> directly
 * and returns a writable pointer to `num_pixels * 4` bytes (or NULL on failure).
 * Eliminates all intermediate malloc + memcpy + alpha-premultiply passes.
 */
typedef uint8_t *(*RafagaAllocPixelsFn)(void *ctx, size_t num_pixels);

typedef struct {
    uint32_t out_width;
    uint32_t out_height;
    uint32_t orig_width;
    uint32_t orig_height;
    int32_t  error;
} RafagaDecodeOut;

/* ======================== libjpeg-turbo (AVX2) ======================== */

struct SafeJpegErr {
    struct jpeg_error_mgr pub;
    jmp_buf setjmp_buffer;
};

static void safe_jpeg_error_exit(j_common_ptr cinfo) {
    struct SafeJpegErr *myerr = (struct SafeJpegErr *)cinfo->err;
    longjmp(myerr->setjmp_buffer, 1);
}

static void safe_jpeg_output_message(j_common_ptr cinfo) {
    (void)cinfo; /* suppress noisy stderr messages on slightly quirky camera JPEGs */
}

/*
 * Decodes JPEG bytes directly into Rust's Vec<Color32> using libjpeg-turbo SIMD.
 * If `max_dim_hint > 0` and the image exceeds it, selects libjpeg-turbo's native
 * DCT scaling (e.g. 4/8 = 1/2 scale: 7728x5152 -> 3864x2576 in ~30 ms, 1/4 RAM).
 */
RafagaDecodeOut rafaga_decode_jpeg(
    const uint8_t *data,
    size_t len,
    uint32_t max_dim_hint,
    RafagaAllocPixelsFn alloc_fn,
    void *alloc_ctx
) {
    RafagaDecodeOut res = { 0, 0, 0, 0, -1 };
    if (!data || len < 4 || !alloc_fn) {
        return res;
    }

    struct jpeg_decompress_struct cinfo;
    struct SafeJpegErr jerr;

    cinfo.err = jpeg_std_error(&jerr.pub);
    jerr.pub.error_exit = safe_jpeg_error_exit;
    jerr.pub.output_message = safe_jpeg_output_message;

    if (setjmp(jerr.setjmp_buffer)) {
        jpeg_destroy_decompress(&cinfo);
        res.error = -2;
        return res;
    }

    jpeg_create_decompress(&cinfo);
    jpeg_mem_src(&cinfo, data, (unsigned long)len);

    if (jpeg_read_header(&cinfo, TRUE) != JPEG_HEADER_OK) {
        jpeg_destroy_decompress(&cinfo);
        res.error = -3;
        return res;
    }

    res.orig_width = (uint32_t)cinfo.image_width;
    res.orig_height = (uint32_t)cinfo.image_height;

    cinfo.out_color_space = JCS_EXT_RGBA;
    cinfo.dct_method = JDCT_ISLOW;
    cinfo.do_fancy_upsampling = TRUE;

    /* Native DCT downscale when requested (e.g. 40 MP -> 10 MP fit-to-screen). */
    if (max_dim_hint > 0 && (cinfo.image_width > max_dim_hint || cinfo.image_height > max_dim_hint)) {
        unsigned int max_src = cinfo.image_width > cinfo.image_height
            ? cinfo.image_width
            : cinfo.image_height;
        /* Pick smallest scale_num/8 that keeps max dimension >= max_dim_hint/1.25 (min 4/8 for crisp 4K+) */
        unsigned int num = 4;
        if ((max_src * 4) / 8 > max_dim_hint) {
            num = 4;
            while (num > 1 && (max_src * num) / 8 > max_dim_hint) {
                num--;
            }
            if ((max_src * num) / 8 < (max_dim_hint * 3) / 4 && num < 8) {
                num++;
            }
        }
        cinfo.scale_num = num;
        cinfo.scale_denom = 8;
    }

    jpeg_start_decompress(&cinfo);

    size_t w = (size_t)cinfo.output_width;
    size_t h = (size_t)cinfo.output_height;
    size_t pixels = w * h;
    if (w == 0 || h == 0 || pixels > (size_t)120000000) {
        jpeg_destroy_decompress(&cinfo);
        res.error = -4;
        return res;
    }

    uint8_t *dst = alloc_fn(alloc_ctx, pixels);
    if (!dst) {
        jpeg_destroy_decompress(&cinfo);
        res.error = -5;
        return res;
    }

    size_t row_stride = w * 4;
    JSAMPROW rows[16];
    while (cinfo.output_scanline < cinfo.output_height) {
        unsigned int remaining = cinfo.output_height - cinfo.output_scanline;
        unsigned int batch = remaining < 16 ? remaining : 16;
        for (unsigned int i = 0; i < batch; i++) {
            rows[i] = dst + ((size_t)(cinfo.output_scanline + i) * row_stride);
        }
        jpeg_read_scanlines(&cinfo, rows, batch);
    }

    jpeg_finish_decompress(&cinfo);
    jpeg_destroy_decompress(&cinfo);

    res.out_width = (uint32_t)w;
    res.out_height = (uint32_t)h;
    res.error = 0;
    return res;
}

/* ======================== libraw_r (thread-safe) ======================== */

/*
 * Thread-safe, read-only decode of a RAW file directly into Rust's Vec<Color32>.
 * quality_mode:
 *   0 = fast half-size real RAW (~10 MP on 40 MP X-Trans sensor, ~99 ms warm)
 *   1 = full-resolution fast linear RAW (~40 MP, ~420 ms warm)
 */
RafagaDecodeOut rafaga_decode_raw(
    const char *path,
    int32_t quality_mode,
    RafagaAllocPixelsFn alloc_fn,
    void *alloc_ctx
) {
    RafagaDecodeOut res = { 0, 0, 0, 0, -1 };
    if (!path || !alloc_fn) {
        return res;
    }

    libraw_data_t *lr = libraw_init(0);
    if (!lr) {
        res.error = -2;
        return res;
    }

    lr->params.use_camera_wb = 1;
    lr->params.output_bps = 8;
    lr->params.output_color = 1;      /* sRGB neutral, no Fujifilm film simulation */
    lr->params.no_auto_bright = 0;    /* compensates Fujifilm DR200/DR400 underexposure */
    lr->params.auto_bright_thr = 0.005f;
    lr->params.user_flip = -1;        /* respect RAW orientation metadata */

    if (quality_mode == 0) {
        lr->params.half_size = 1;
        lr->params.user_qual = 0;
    } else {
        lr->params.half_size = 0;
        lr->params.user_qual = 0;
    }

    int rc = libraw_open_file(lr, path);
    if (rc != 0) {
        res.error = rc;
        libraw_close(lr);
        return res;
    }

    rc = libraw_unpack(lr);
    if (rc != 0) {
        res.error = rc;
        libraw_close(lr);
        return res;
    }

    rc = libraw_dcraw_process(lr);
    if (rc != 0) {
        res.error = rc;
        libraw_close(lr);
        return res;
    }

    int err = 0;
    libraw_processed_image_t *img = libraw_dcraw_make_mem_image(lr, &err);
    if (!img) {
        res.error = err ? err : -3;
        libraw_close(lr);
        return res;
    }

    if (img->type != LIBRAW_IMAGE_BITMAP || img->bits != 8 || (img->colors != 3 && img->colors != 1)) {
        libraw_dcraw_clear_mem(img);
        libraw_close(lr);
        res.error = -4;
        return res;
    }

    size_t w = (size_t)img->width;
    size_t h = (size_t)img->height;
    size_t pixels = w * h;
    if (w == 0 || h == 0 || pixels > (size_t)120000000) {
        libraw_dcraw_clear_mem(img);
        libraw_close(lr);
        res.error = -5;
        return res;
    }

    uint8_t *dst = alloc_fn(alloc_ctx, pixels);
    if (!dst) {
        libraw_dcraw_clear_mem(img);
        libraw_close(lr);
        res.error = -6;
        return res;
    }

    const uint8_t *src = img->data;
    if (img->colors == 3) {
        for (size_t i = 0; i < pixels; i++) {
            size_t s = i * 3;
            size_t d = i * 4;
            dst[d + 0] = src[s + 0];
            dst[d + 1] = src[s + 1];
            dst[d + 2] = src[s + 2];
            dst[d + 3] = 255;
        }
    } else {
        for (size_t i = 0; i < pixels; i++) {
            uint8_t v = src[i];
            size_t d = i * 4;
            dst[d + 0] = v;
            dst[d + 1] = v;
            dst[d + 2] = v;
            dst[d + 3] = 255;
        }
    }

    res.out_width = (uint32_t)w;
    res.out_height = (uint32_t)h;
    res.orig_width = (uint32_t)w;
    res.orig_height = (uint32_t)h;
    res.error = 0;

    libraw_dcraw_clear_mem(img);
    libraw_close(lr);
    return res;
}
