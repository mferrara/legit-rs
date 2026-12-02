# Conformance fixtures

`tasks.json` and `results.json` hold the v1 task and result envelopes the contract describes, one
case per kind: tasks with and without the optional fields, an image task, a task whose payload is
a reference, a success of each shape, an error of every type the contract names, a result from an
older worker without an `error_type`, and the answer to an entry a worker can't read, whose
`task_id` is outside the rules and whose identity fields are `unknown`. Each case gives the typed
values a builder is called with (`build`), the exact fields in order (`fields`), and the behaviour
it pins down (`pins`), such as "the caller sets `reply_to` and `deadline_ms` itself, over anything
the envelope had".

The order of the fields is this crate's; the names and values are the contract's, which reads and
writes the fields as maps. The values themselves, such as ids, model names and payloads, are made
up.

`fast.json` holds the fast lane's: the requests a caller sends, the replies a fast worker writes,
among them the `internal` error a request gets when its handler abandons it or the worker stops
while it runs, and which reply keys a worker of a given kind answers.
