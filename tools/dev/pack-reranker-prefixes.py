"""Pack shared token prefixes in the original YivacyIME v6 ONNX graph.

Run with Python, numpy and onnx. The source model is available from Git at
5c888d49:assets/reranker/yivacyime_lm_v6.int8.onnx. The generated graph keeps
the original opset, weights and [batch, sequence] -> [batch, sequence, vocab]
interface. No Python dependencies are needed at inference time.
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
    shape = op("Shape", ["input_ids"], "input_shape")
    width = op("Gather", [shape, one], "width")
    pos = op("Range", [zero, width, one], "pos")
    col = op("Unsqueeze", [pos, const("axis1", [1])], "col")
    visible = op("LessOrEqual", [pos, col], "visible")

    # Every (row, position) is identified by the exact sequence up to that
    # position. -1 is outside the tokenizer vocabulary, including padding.
    ids = op("Unsqueeze", ["input_ids", "axis1"], "ids3")
    padded = op("Where", [visible, ids, const("invalid", -1)], "padded")
    width_vec = op("Unsqueeze", [width, const("axis0", [0])], "width1")
    size = op("Concat", [flat, width_vec], "size", axis=0)
    prefixes = op("Reshape", [padded, size], "prefixes")
    op("Unique", [prefixes], ["unique", "first", "inverse", "counts"], axis=0, sorted=0)
    index = op("Reshape", ["inverse", shape], "index")
    tokens = op("Reshape", ["input_ids", flat], "tokens")
    unique = op("Gather", [tokens, "first"], "unique_tokens")
    inputs = op("Unsqueeze", [unique, "axis0"], "packed_ids")
    positions = op("Mod", ["first", width], "positions")
    for name, table in [("cos", 1), ("sin", 12)]:
        op("Gather", [f"/blocks.0/attn/rope/Constant_{table}_output_0", positions], name)

    causal = op("Where", [visible, const("fz", 0, np.float32),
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
    rows = op("Div", ["first", width], "rows")
    ancestors = op("Gather", [index, rows], "ancestors")
    mask = op("Gather", [causal, positions], "ancestor_mask")
    count = op("Shape", ["first"], "u")
    heads = op("Concat", ["singleton", "headcount", count], "head_rows", axis=0)
    sequence_shape = op("Concat", [heads, width_vec], "huseq", axis=0)
    square = op("Concat", [heads, count], "square", axis=0)
    indices = op("Expand", [ancestors, sequence_shape], "indices")
    fill = op("Expand", ["fz", square], "fill")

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

    # Prune the superseded shape computations and causal masks.
    needed = {"logits"}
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
