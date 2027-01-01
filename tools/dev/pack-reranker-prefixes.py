"""Pack shared token prefixes in the original YivacyIME v6 ONNX graph.

Run with Python, numpy and onnx. The source model is available from Git at
5c888d49:assets/reranker/yivacyime_lm_v6.int8.onnx. The generated graph keeps
the original opset, weights and [batch, sequence] -> [batch, sequence, vocab]
interface. Optional inputs let the scorer pass newly packed tokens and cached
quantized attention state. No Python dependencies are needed at inference time.
"""

import argparse
import hashlib
from pathlib import Path

import numpy as np
import onnx
from onnx import helper, numpy_helper


SOURCE_SHA256 = "bfba13b3006a3e8420d8e766c3b043181796b5bfd08c74c065fc1f83ff0571b2"


def optimize(source: Path, destination: Path) -> None:
    data = source.read_bytes()
    if hashlib.sha256(data).hexdigest() != SOURCE_SHA256:
        raise ValueError("Expected the original v6 int8 graph")
    model = onnx.load_from_string(data)
    graph = model.graph
    nodes = list(graph.node)
    del graph.node[:]
    del graph.value_info[:]  # The original intermediate shapes describe dense batches.

    def const(name, value, dtype=np.int64):
        graph.initializer.append(numpy_helper.from_array(np.asarray(value, dtype=dtype), name))
        return name

    def op(kind, inputs, output, **attrs):
        outputs = [output] if isinstance(output, str) else output
        graph.node.append(helper.make_node(kind, inputs, outputs, name="prefix/" + outputs[0], **attrs))
        return outputs[0]

    # Keep the original constants, including the learned weights and RoPE tables.
    embedding = next(i for i, n in enumerate(nodes) if n.name == "/tok_emb/Gather")
    graph.node.extend(nodes[:embedding])
    zero = const("zero", 0)
    one = const("one", 1)
    flat = const("flat", [-1])
    const("axis0", [0])
    const("axis1", [1])
    const("invalid", -1)
    tensor = onnx.TensorProto
    state_shape = [16, 8, "history", 64]  # K, V for each of eight layers
    for name, dtype, dims in [
        ("query_pos", tensor.INT64, ["n"]),
        ("paths", tensor.INT64, ["n", "width"]),
        ("previous", tensor.UINT8, state_shape),
    ]:
        value = helper.make_tensor_type_proto(dtype, dims)
        graph.input.append(helper.make_value_info(name, helper.make_optional_type_proto(value)))

    # The normal dense input and a prepacked incremental batch share the same
    # transformer. Both branches supply token IDs, RoPE positions, ancestry,
    # output row indices and a (possibly empty) bank of previous keys/values.
    def branch(incremental):
        parts = []

        def emit(kind, inputs, output, **attrs):
            outputs = [output] if isinstance(output, str) else output
            parts.append(helper.make_node(kind, inputs, outputs, **attrs))

        if incremental:
            emit("Identity", ["input_ids"], "ids")
            emit("OptionalGetElement", ["query_pos"], "pos")
            emit("OptionalGetElement", ["paths"], "path")
            emit("OptionalGetElement", ["previous"], "state")
            emit("Shape", ["pos"], "extent")
            emit("Gather", ["extent", zero], "length")
            emit("Range", [zero, "length", one], "order")
            emit("Unsqueeze", ["order", "axis0"], "mapping")
        else:
            # -1 is outside the vocabulary, including padding.
            emit("Shape", ["input_ids"], "input_shape")
            emit("Gather", ["input_shape", one], "width")
            emit("Range", [zero, "width", one], "steps")
            emit("Unsqueeze", ["steps", "axis1"], "col")
            emit("LessOrEqual", ["steps", "col"], "visible")
            emit("Unsqueeze", ["input_ids", "axis1"], "ids3")
            emit("Where", ["visible", "ids3", "invalid"], "padded")
            emit("Unsqueeze", ["width", "axis0"], "width1")
            emit("Concat", [flat, "width1"], "size", axis=0)
            emit("Reshape", ["padded", "size"], "prefixes")
            emit("Unique", ["prefixes"], ["unique", "first", "inverse", "counts"],
                 axis=0, sorted=0)
            emit("Reshape", ["inverse", "input_shape"], "mapping")
            emit("Reshape", ["input_ids", flat], "tokens")
            emit("Gather", ["tokens", "first"], "unique_tokens")
            emit("Unsqueeze", ["unique_tokens", "axis0"], "ids")
            emit("Mod", ["first", "width"], "pos")
            emit("Div", ["first", "width"], "rows")
            emit("Gather", ["mapping", "rows"], "path")
            empty = np.empty((16, 8, 0, 64), np.uint8)
            emit("Constant", [], "state", value=numpy_helper.from_array(empty))

        info = helper.make_tensor_value_info
        return helper.make_graph(parts, "incremental" if incremental else "dense", [], [
            info("ids", tensor.INT64, [1, "n"]),
            info("pos", tensor.INT64, ["n"]),
            info("path", tensor.INT64, ["n", "width"]),
            info("mapping", tensor.INT64, ["batch", "seq"]),
            info("state", tensor.UINT8, state_shape),
        ])

    mode = op("OptionalHasElement", ["query_pos"], "incremental")
    inputs, positions, ancestors, index, past = "packed_ids", "positions", "ancestors", "index", "past"
    op("If", [mode], [inputs, positions, ancestors, index, past],
       then_branch=branch(True), else_branch=branch(False))
    for name, table in [("cos", 1), ("sin", 12)]:
        op("Gather", [f"/blocks.0/attn/rope/Constant_{table}_output_0", positions], name)

    width = op("Gather", [op("Shape", [ancestors], "path_shape"), one], "width")
    width_vec = op("Unsqueeze", [width, "axis0"], "width_vec")
    columns = op("Range", [zero, width, one], "columns")
    visible = op("LessOrEqual", [columns, op("Unsqueeze", [positions, "axis1"], "col")], "visible")
    mask = op("Where", [visible, const("fz", 0, np.float32),
                        const("fm", -np.inf, np.float32)], "mask")
    const("matrix", [-1, 7320])
    const("packedShape", [1, -1, 512])
    const("headShape", [1, -1, 8, 64])
    const("singleton", [1])
    const("headcount", [8])
    const("half", [32])
    const("rotaryScale", np.sqrt(np.float32(1 / 8)), np.float32)

    # Each unique query uses the keys of its first occurrence, in the original
    # order and at the original width. Changing the softmax reduction order can
    # move probabilities across int8 rounding thresholds.
    count = op("Shape", [positions], "u")
    history = op("Gather", [op("Shape", [past], "past_shape"), const("axis2", [2])], "history")
    total = op("Add", [history, count], "total")
    heads = op("Concat", ["singleton", "headcount", count], "head_rows", axis=0)
    sequence_shape = op("Concat", [heads, width_vec], "huseq", axis=0)
    grid = op("Concat", [heads, total], "grid", axis=0)
    indices = op("Expand", [ancestors, sequence_shape], "indices")
    fill = op("Expand", ["fz", grid], "fill")

    present = {}
    for node in nodes[embedding:]:
        if node.name == "/tok_emb/Gather":
            node.input[1] = inputs
        if "/attn/" in node.name:
            block, kind = node.name.split("/attn/")
            if kind in ("Reshape", "Reshape_1", "Reshape_2"):
                node.input[1] = "headShape"
            elif kind.startswith("rope"):
                match kind.split("/")[-1]:
                    case "Mul":
                        node.input[1] = "cos"
                    case "Mul_1":
                        node.input[1] = "sin"
                    case "Slice_2":
                        node.input[1] = "half"
                    case "Slice_3":
                        node.input[2] = "half"
            elif kind in ("Mul_3", "Mul_4"):
                node.input[1] = "rotaryScale"
            elif kind in ("Mul_4_output_0_DequantizeLinear", "Transpose_2_output_0_DequantizeLinear"):
                # Preserve the original quantization points. Cache keys after
                # rotation and scaling, and values before attention weighting.
                key = kind.startswith("Mul_4")
                slot = 2 * int(block.split(".")[1]) + int(not key)
                previous = op("Gather", [past, const(f"slot{slot}", [slot])], f"past{slot}")
                state = node.input[0]
                if key:
                    state = op("Transpose", [state], f"key{slot}", perm=[0, 1, 3, 2])
                present[slot] = state
                joined = op("Concat", [previous, state], f"joined{slot}", axis=2)
                if key:
                    joined = op("Transpose", [joined], f"keys{slot}", perm=[0, 1, 3, 2])
                node.input[0] = joined
            elif kind == "Add_1":
                node.input[0] = op("GatherElements", [node.input[0], indices],
                                   block + "/sequence", axis=3)
                node.input[1] = mask
            elif kind == "Softmax_output_0_QuantizeLinear":
                # A row has distinct prefixes at every position. Scattering
                # therefore writes each probability once, with zeros elsewhere.
                node.input[0] = op("ScatterElements", [fill, indices, node.input[0]],
                                   block + "/restore", axis=3)
            elif kind == "Reshape_3":
                node.input[1] = "packedShape"
        if node.output[0] == "logits":
            vocab = op("Reshape", [node.input[0], "matrix"], "vocab")
            node.input[0] = op("Gather", [vocab, index], "restore")
        graph.node.append(node)

    op("Concat", [present[i] for i in range(16)], "present", axis=0)
    graph.output.append(helper.make_tensor_value_info("present", tensor.UINT8, [16, 8, "n", 64]))
    # Expose the existing quantized logits and their exact dequantization
    # table so the worker can retain a vocabulary row in one byte per token.
    graph.output.append(helper.make_tensor_value_info("vocab", tensor.UINT8, ["n", 7320]))
    codes = const("codes", np.arange(256), np.uint8)
    op("DequantizeLinear", [codes, "logits_scale", "logits_zero_point"], "levels")
    graph.output.append(helper.make_tensor_value_info("levels", tensor.FLOAT, [256]))

    # Prune the superseded shape computations and causal masks.
    needed = {output.name for output in graph.output}
    needed.update([zero, one, flat, "axis0", "axis1", "invalid"])  # captured by If branches
    kept = []
    for node in reversed(graph.node):
        if needed.intersection(node.output):
            kept.append(node)
            needed.update(node.input)
    del graph.node[:]
    graph.node.extend(reversed(kept))
    tensors = [tensor for tensor in graph.initializer if tensor.name in needed]
    del graph.initializer[:]
    graph.initializer.extend(tensors)
    onnx.checker.check_model(model)
    onnx.save(model, destination)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("destination", type=Path)
    args = parser.parse_args()
    optimize(args.source, args.destination)
