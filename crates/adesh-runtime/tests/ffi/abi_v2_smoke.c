#include "adesh_abi_v2.h"
#include <assert.h>
#include <stddef.h>
_Static_assert(sizeof(AdeshV2Value) == 24, "value size");
_Static_assert(offsetof(AdeshV2Value, payload) == 8, "payload offset");
_Static_assert(sizeof(AdeshV2Reply) == 32, "reply size");
_Static_assert(sizeof(AdeshV2Negotiation) == 24, "negotiation size");
int main(void) {
    AdeshV2Negotiation n = adesh_v2_negotiate(2, ADESH_V2_FEATURES);
    assert(n.status == ADESH_V2_OK && n.descriptor.version == 2);
    assert(adesh_v2_negotiate(1, 0).status == ADESH_V2_VERSION_MISMATCH);
    AdeshV2Reply s = adesh_v2_string_new((const uint8_t *)"abc", 3);
    AdeshV2Reply a = adesh_v2_array_new();
    assert(s.status == 0 && a.status == 0);
    AdeshV2Reply b = adesh_v2_append(a.value, s.value);
    assert(b.status == 0);
    AdeshV2Reply x = adesh_v2_index(b.value, 0);
    assert(x.status == 0);
    AdeshV2Reply moved = adesh_v2_transfer(x.value);
    assert(moved.status == 0);
    assert(adesh_v2_validate(x.value) == ADESH_V2_INVALID_HANDLE);
    assert(adesh_v2_release(moved.value) == 0);
    assert(adesh_v2_release(moved.value) == ADESH_V2_INVALID_HANDLE);
    assert(adesh_v2_release(s.value) == 0);
    assert(adesh_v2_release(a.value) == 0);
    assert(adesh_v2_release(b.value) == 0);
    return 0;
}
