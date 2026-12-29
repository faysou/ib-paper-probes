import re
import struct
from datetime import UTC, datetime

PROTOBUF_OFFSET = 200
MAX_FRAME_LENGTH = 0xFFFFFF
MESSAGE_TYPES = {
    3: "OrderStatus",
    4: "Error",
    5: "OpenOrder",
    11: "ExecutionData",
    53: "OpenOrderEnd",
    55: "ExecutionDataEnd",
    59: "CommissionReport",
    101: "CompletedOrder",
    102: "CompletedOrdersEnd",
}
STATUS = rb"[A-Za-z]{1,32}"
QUANTITY = rb"[+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?"
EXECUTION_ID = rb"[0-9a-fA-F]+(?:\.[0-9a-fA-F]+)+"
ORDER_REF = rb"O-[0-9]{8}-[0-9]{6}-[0-9]{3}-[0-9]{3}-[0-9]+"
EXECUTION_TIME = rb"[0-9]{8}[- ] ?[0-9]{2}:[0-9]{2}:[0-9]{2}(?:Z| [A-Za-z0-9_+/-]+)?"


def utc_stamp(timespec="microseconds"):
    return datetime.now(UTC).isoformat(timespec=timespec).replace("+00:00", "Z")


async def read_frame_body(reader, header=None):
    size = int.from_bytes(header or await reader.readexactly(4), "big")
    if size < 4 or size > MAX_FRAME_LENGTH:
        raise ValueError("invalid frame length")
    return await reader.readexactly(size)


async def paper_handshake(reader, writer, account, start, receive):
    writer.write(b"API\0" + length_frame(b"v213..228"))
    await writer.drain()
    ack = await read_frame_body(reader)
    if int(ack.split(b"\0", 1)[0]) < 213:
        raise ValueError("TWS does not support the required protobuf messages")
    start()
    await writer.drain()
    ready = set()
    while ready != {209, 215}:
        body = await read_frame_body(reader)
        code = int.from_bytes(body[:4], "big")
        if code == 215 and protobuf_fields(body[4:]).get((1, 2)) != account:
            raise ValueError("paper account mismatch")
        if code in (209, 215):
            ready.add(code)
        else:
            receive(body)


def protobuf_request(code, payload=b""):
    return length_frame((PROTOBUF_OFFSET + code).to_bytes(4, "big") + payload)


def length_frame(body):
    return len(body).to_bytes(4, "big") + body


def encode_varint(value):
    result = bytearray()
    while value > 127:
        result.append((value & 127) | 128)
        value >>= 7
    result.append(value)
    return bytes(result)


def integer_field(field, value):
    return encode_varint(field << 3) + encode_varint(value)


def bytes_field(field, value):
    return encode_varint((field << 3) | 2) + encode_varint(len(value)) + value


def describe_frame(body):
    code = int.from_bytes(body[:4], "big")
    protobuf = code > PROTOBUF_OFFSET
    message_type = code - PROTOBUF_OFFSET if protobuf else code
    if message_type not in MESSAGE_TYPES:
        return None
    prefix = f"type={MESSAGE_TYPES[message_type]} msg_id={message_type}"
    if not protobuf:
        return f"{prefix} decode=unsupported_text"
    try:
        fields = decode_order_fields(message_type, body[4:])
    except ValueError:
        return f"{prefix} decode=invalid_protobuf"
    return prefix + "".join(f" {key}={value}" for key, value in fields.items())


# Tags match src/proto/protobuf.rs in rust-ibapi 6ea10d2. Commission carries only the
# execution ID as an order key. Keep absent fields explicit and join on execution ID.
def decode_order_fields(message_type, payload):
    row = protobuf_fields(payload)
    if message_type == 4:
        return {"req": signed(row, 1, 32), "code": signed(row, 3, 32)}
    if message_type == 55:
        return {"req": signed(row, 1, 32)}
    if message_type in (53, 102):
        return {}
    fields = dict.fromkeys(("order_id", "perm_id", "status", "filled", "account"), "-")
    if message_type == 3:
        fields.update(
            order_id=signed(row, 1, 32),
            perm_id=signed(row, 6, 64),
            status=text_field(row, 2, STATUS),
            filled=text_field(row, 3, QUANTITY),
            client_id=signed(row, 9, 32),
        )
    elif message_type in (5, 101):
        order_tag = 3 if message_type == 5 else 2
        order = protobuf_fields(row.get((order_tag, 2), b""))
        state = protobuf_fields(row.get((order_tag + 1, 2), b""))
        order_id = signed(order, 2, 32)
        if message_type == 5:
            route_order_id = signed(row, 1, 32)
            if order_id == "-":
                order_id = route_order_id
            fields["route_order_id"] = route_order_id
        fields.update(
            order_id=order_id,
            perm_id=signed(order, 3, 64),
            status=text_field(state, 1, STATUS),
            filled=text_field(order, 115, QUANTITY),
            account=masked_account(order, 12),
            client_id=signed(order, 1, 32),
        )
    elif message_type == 11:
        execution = protobuf_fields(row.get((3, 2), b""))
        fields.update(
            order_id=signed(execution, 1, 32),
            perm_id=signed(execution, 9, 64),
            filled=text_field(execution, 12, QUANTITY),
            account=masked_account(execution, 4),
            client_id=signed(execution, 10, 32),
            req=signed(row, 1, 32),
            exec_id=text_field(execution, 2, EXECUTION_ID),
            shares=text_field(execution, 7, QUANTITY),
        )
        if (8, 1) in execution:
            fields["price"] = struct.unpack("<d", execution[8, 1])[0]
    elif message_type == 59:
        fields["exec_id"] = text_field(row, 1, EXECUTION_ID)
        if (2, 1) in row:
            fields["fee"] = struct.unpack("<d", row[2, 1])[0]
    return fields


def signed(fields, tag, bits):
    value = fields.get((tag, 0))
    if value is None:
        return "-"
    sign_bit = 1 << (bits - 1)
    return ((value & ((1 << bits) - 1)) ^ sign_bit) - sign_bit


def text_field(fields, tag, pattern):
    data = fields.get((tag, 2))
    if data and re.fullmatch(pattern, data):
        return data.decode("ascii")
    return "-"


def masked_account(fields, tag):
    return "DU***" if fields.get((tag, 2)) else "-"


def protobuf_fields(payload):
    fields = {}
    pos = 0
    while pos < len(payload):
        key, pos = varint(payload, pos)
        tag, wire = divmod(key, 8)
        if not tag:
            raise ValueError("zero protobuf tag")
        if wire == 0:
            value, pos = varint(payload, pos)
        else:
            if wire == 2:
                length, pos = varint(payload, pos)
            elif wire in (1, 5):
                length = 8 if wire == 1 else 4
            else:
                raise ValueError("unsupported protobuf wire type")
            end = pos + length
            if end > len(payload):
                raise ValueError("truncated protobuf field")
            value = payload[pos:end]
            pos = end
        fields[tag, wire] = value
    return fields


def varint(payload, pos):
    value = 0
    for shift in range(0, 64, 7):
        if pos == len(payload) or (shift == 63 and payload[pos] > 1):
            break
        byte = payload[pos]
        pos += 1
        value |= (byte & 127) << shift
        if byte < 128:
            return value, pos
    raise ValueError("invalid protobuf varint")
