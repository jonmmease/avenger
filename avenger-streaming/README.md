# Event streams

A document owns an input sequence. Each reachable declaration compiles to a producer with its own output sequence. Rows move through filters, projections, ordered merges and resumable pattern recognition. A producer can feed the next stage without retaining output. A reader keeps an unread suffix until its statement advances. The host may record deliveries independently.

See [the SQL guide](../avenger-sql/SPEC.md#events) for examples. The `reuse`, `small` and `chain` modules also serve ordinary batch plans.
