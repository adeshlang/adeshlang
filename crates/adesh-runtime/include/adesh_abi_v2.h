#ifndef ADESH_ABI_V2_H
#define ADESH_ABI_V2_H
#include <stdint.h>
#include <stddef.h>
#ifdef __cplusplus
extern "C" {
#endif
typedef struct { uint32_t version, size; uint64_t features; } AdeshV2Descriptor;
typedef struct { uint32_t tag, reserved; uint64_t payload, runtime; } AdeshV2Value;
typedef struct { uint32_t status, reserved; AdeshV2Descriptor descriptor; } AdeshV2Negotiation;
typedef struct { uint32_t status, reserved; AdeshV2Value value; } AdeshV2Reply;
enum { ADESH_V2_OK=0, ADESH_V2_VERSION_MISMATCH=1, ADESH_V2_UNSUPPORTED=2,
       ADESH_V2_INVALID_HANDLE=3, ADESH_V2_INVALID_POINTER=4,
       ADESH_V2_ALLOCATION_FAILURE=5, ADESH_V2_TYPE_MISMATCH=6,
       ADESH_V2_RUNTIME_FAILURE=7, ADESH_V2_OWNERSHIP=8 };
enum { ADESH_V2_NULL=0, ADESH_V2_BOOL=1, ADESH_V2_I64=2, ADESH_V2_F64=3, ADESH_V2_REF=4 };
#define ADESH_V2_FEATURES UINT64_C(3)
AdeshV2Negotiation adesh_v2_negotiate(uint32_t version, uint64_t required);
uint32_t adesh_v2_validate(AdeshV2Value value);
uint32_t adesh_v2_release(AdeshV2Value value);
AdeshV2Reply adesh_v2_transfer(AdeshV2Value value);
AdeshV2Reply adesh_v2_index(AdeshV2Value value, uint64_t index);
AdeshV2Reply adesh_v2_append(AdeshV2Value array, AdeshV2Value item);
/* Nonempty input must point to len readable, immutable bytes for the call. */
AdeshV2Reply adesh_v2_string_new(const uint8_t *ptr, size_t len);
AdeshV2Reply adesh_v2_array_new(void);
#ifdef __cplusplus
}
#endif
#endif
