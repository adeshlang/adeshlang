# Compatibility

V2 uses separate adesh_v2_ symbols. Existing v1 symbols and generated code remain unchanged. V1 tagged words cannot be passed as v2 Values. Negotiation rejects versions other than 2 and unknown required features.

The runtime static library contains the exports and adeshlink recognizes the adesh_ symbol prefix. The JIT resolver registers v2 exports. Existing native lowering does not emit v2 calls. Platform ABI compatibility needs target-specific executable verification.
