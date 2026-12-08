// C ABI of the Rust DSP core (diviora-dsp/src/ffi.rs), linked as diviora_dsp.lib.
#pragma once
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct DvrEngine DvrEngine;

// Compile Equalizer APO text for one stream format. Returns NULL for "pass-through"
// (no stages or error). device_name: optional NUL-terminated UTF-16 endpoint name.
DvrEngine* dvr_engine_create(const uint8_t* text, size_t text_len, const uint16_t* device_name,
                             uint32_t sample_rate, uint32_t channels,
                             uint32_t* out_stage_count, uint32_t* out_warning_count);

// Real-time safe, in place. No-op if engine is NULL or channels mismatch.
void dvr_engine_process(DvrEngine* engine, float* buffer, uint32_t frames, uint32_t channels);

// Never call on the real-time thread.
void dvr_engine_destroy(DvrEngine* engine);

// Configuration sealed into the DLL file by the developer "Generate DLL" tool.
// blob: the sealed block from the end of the DLL file. Returns the UTF-8 text (free with
// dvr_bytes_free) or NULL if the block was changed or damaged.
uint8_t* dvr_embedded_open(const uint8_t* blob, size_t blob_len, size_t* out_len);
void dvr_bytes_free(uint8_t* p, size_t len);
// Same, for a DLL sealed for one PC: guid = this PC's MachineGuid (UTF-8).
uint8_t* dvr_embedded_open_on(const uint8_t* blob, size_t blob_len, const uint8_t* guid, size_t guid_len, size_t* out_len);

// 1 if this build may play the configuration (signed by the developer, or no developer key
// built in), else 0. dvr_engine_create applies the same rule.
int32_t dvr_config_allowed(const uint8_t* text, size_t text_len);

#ifdef __cplusplus
}
#endif
