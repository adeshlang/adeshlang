# Safety review

The v2 exports catch unwinding panics and deliberately forget caught payloads because their destructors can panic. Panic-abort builds still terminate on panic. The workspace release profiles specify panic=abort. This is not a guarantee of recovery from allocation failure or stack overflow.

Slot generations increase on removal. Exhausted slots are retired. Runtime IDs are allocated without wraparound. Lookup checks runtime identity, generation and live state under a mutex. A poisoned mutex returns RuntimeFailure. A handle matching an existing live token cannot be distinguished from a copied token.

The string constructor requires a valid caller-provided range. Null and excessive length checks cannot establish allocation provenance, readability or lifetime. Legacy exports retain their previous contracts and have not all been hardened. See AUDIT.md for initial findings.
