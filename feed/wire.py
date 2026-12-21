"""Small wire-compatible projection of the public Upstox V3 protobuf schema.

Only decode fields needed by this single-equity reader. The wire numbers,
wire types and relevant oneof tags follow the linked schema in README.md.
"""
from google.protobuf import descriptor_pb2 as pb, descriptor_pool, message_factory


def _projection():
    spec = pb.FileDescriptorProto(name="top.proto", package="top", syntax="proto3")
    field = pb.FieldDescriptorProto

    def message(name, fields, *, mapping=False, union=()):
        desc = spec.message_type.add(name=name)
        desc.options.map_entry = mapping
        if union:
            desc.oneof_decl.add(name="body")
        for number, label, kind in fields:
            tag = desc.field.add(name=label, number=number, label=field.LABEL_OPTIONAL)
            if isinstance(kind, str):
                tag.type = field.TYPE_MESSAGE
                tag.type_name = ".top." + kind.lstrip("*")
                if kind.startswith("*"):
                    tag.label = field.LABEL_REPEATED
            else:
                tag.type = kind
            if number in union:
                tag.oneof_index = 0

    # Nonnegative enum values are varints. Keep them as int32 for strict checks.
    i64, i32, dbl, txt = field.TYPE_INT64, field.TYPE_INT32, field.TYPE_DOUBLE, field.TYPE_STRING
    message("Ignored", [])
    message("Level", [(1, "bq", i64), (2, "bid", dbl), (3, "aq", i64), (4, "ask", dbl)])
    message("Book", [(1, "levels", "*Level")])
    message("Equity", [(2, "book", "Book")])
    message("Full", [(1, "equity", "Equity"), (2, "index", "Ignored")], union=(1, 2))
    message("Feed", [(1, "ltpc", "Ignored"), (2, "full", "Full"), (3, "other", "Ignored"),
                     (4, "mode", i32)], union=(1, 2, 3))
    message("Segment", [(1, "key", txt), (2, "value", i32)], mapping=True)
    message("Info", [(1, "status", "*Segment")])
    message("Instrument", [(1, "key", txt), (2, "value", "Feed")], mapping=True)
    message("Envelope", [(1, "kind", i32), (2, "feeds", "*Instrument"),
                         (3, "ms", i64), (4, "info", "Info")])
    pool = descriptor_pool.DescriptorPool()
    pool.Add(spec)
    return message_factory.GetMessageClass(pool.FindMessageTypeByName("top.Envelope"))


Envelope = _projection()
