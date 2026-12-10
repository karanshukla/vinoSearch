---
title: Performance and models
nav_order: 6
---

# Performance and models

## Hardware and estimation

Indexing and queries run fastest and at lowest power on an Intel NPU, falling back to GPU or CPU when no NPU is available. Compiled OpenVINO models are cached on disk after the first load, and `vinosearch` unloads models from memory after idle time (`idle_unload_minutes`, default `5`).

Run `vinosearch estimate <folder>` to estimate indexing time and disk usage for a directory before indexing it.

## Text

Text embeddings use [EmbeddingGemma 2](https://huggingface.co/google/embeddinggemma-2), packaged as [arankays/embeddinggemma-2-text-int8-cw-onnx](https://huggingface.co/arankays/embeddinggemma-2-text-int8-cw-onnx) (INT8) with a fix for an OpenVINO rotary embedding conversion bug.

## Images

Image search uses EmbeddingGemma 2's vision encoder rewritten with static tensor shapes for NPU compilation, published as [arankays/embeddinggemma-2-vision-static-onnx](https://huggingface.co/arankays/embeddinggemma-2-vision-static-onnx) (fp32, downloaded when image or media indexing is enabled).

## OCR

Text inside images and scanned PDFs is read by PaddleOCR's PP-OCRv6 small detector and recognizer at [arankays/pp-ocrv6-small-onnx](https://huggingface.co/arankays/pp-ocrv6-small-onnx), compiled with static shapes for NPU execution. It supports Chinese, Japanese, English, and Latin-script languages; it does not currently read Cyrillic, Arabic, or Korean.

The models are licensed under Apache 2.0 (EmbeddingGemma by Google DeepMind, PP-OCRv6 by PaddleOCR).
