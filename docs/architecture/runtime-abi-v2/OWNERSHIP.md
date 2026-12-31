# Ownership

A reference returned successfully owns one table entry. Copying the Value bits does not retain ownership. Release exactly once with adesh_v2_release. Primitive values need no release. Transfer consumes the old reference and returns a fresh owned reference on success. A failed transfer leaves the original live. Copies of a released or transferred reference are stale.

Operations borrow inputs for the duration of the call. Array append copies its input into a new array. String construction copies borrowed bytes. The caller must provide a readable, immutable allocation for the entire nonempty byte range. Null is accepted for zero length. A non-null address alone cannot establish validity.

The table serializes operations. A reference may be used from multiple threads while its owner ensures its lifetime. Racing release with an operation may return InvalidHandle. Runtime IDs reject handles from other tables in the same process. Tokens are not security credentials and must not be treated as unguessable capabilities.
