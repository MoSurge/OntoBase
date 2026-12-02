# Equal-token Grounded QA

Run from the checkout with the workspace Rust toolchain and Python 3.11 or newer.

~~~sh
python benches/run.py --suite qa --profile release --seed 42 --output results/v0.1
python benches/run.py --suite qa --profile ci --seed 42 --output results/smoke
~~~

The release panel has 24 questions, 22 answerable, over 32 short evidence records. The CI panel uses six questions from the same corpus. Both cover multihop and temporal questions and prehistory abstention. The inputs ship with the repository and retrieval needs no model. The small, adapted panels measure these particular fixtures. They do not establish performance on either full upstream benchmark.

## Data and attribution

* **2WikiMultihopQA.** Xanh Ho, Anh-Khoa Duong Nguyen, Saku Sugawara and Akiko Aizawa, *Constructing a Multi-hop QA Dataset for Comprehensive Evaluation of Reasoning Steps* (2020). We selected the first ten compositional examples in file order from the maintainer's pinned dev parquet. We use its structured Wikidata evidence triples, rephrase its questions and omit Wikipedia article prose. The two annotated supporting statements are graded together. The maintainer identifies the dataset as Apache-2.0. The repository root includes the [Apache license](../../LICENSE). [Maintainer's dataset and license](https://huggingface.co/datasets/xanhho/2WikiMultihopQA) · [Pinned artifact](https://huggingface.co/datasets/xanhho/2WikiMultihopQA/blob/612bc50/dev.parquet) · [Paper](https://aclanthology.org/2020.coling-main.580/)
* **LongMemEval.** Di Wu and collaborators, *LongMemEval: Benchmarking Chat Assistants on Long-Term Interactive Memory*. Six explicitly identified knowledge-update cases supply dated fictional memory updates. We project two session observations per topic into half-open business-time intervals, author compact evidence sentences and questions, and grade a historical and a later snapshot per topic. Two additional prehistory snapshots have no supporting statement. The evaluation times and passage IDs are OntoBase adaptations. We redistribute these adaptations under the source data distribution's MIT license and include its notice. [Maintainer's dataset and license](https://huggingface.co/datasets/xiaowu0162/longmemeval) · [Pinned oracle artifact](https://huggingface.co/datasets/xiaowu0162/longmemeval/blob/2ec2a55/longmemeval_oracle) · [License notice](LICENSE-LongMemEval.txt) · [Authors' repository](https://github.com/xiaowu0162/LongMemEval)

[samples.json](samples.json) records upstream question IDs, original artifact SHA-256 digests, evidence IDs, accepted answer aliases and the derived time windows. The benchmark takes its SHA-256 over the fixture bytes at runtime. No third-party chat logs, model weights or article paragraphs are required.

## Retrieval and scoring

The Rust example builds an actual embedded database, writes externally sourced evidence and vectors in one batch, waits for entailment, then runs each question at one source commit, principal, namespace and business instant. English Unicode words and bigrams map to a 256-dimensional normalized signed SHA-256 hash vector using the requested seed, without training. Passage IDs and answer labels are excluded from the embeddings. Shared fixture terms generate ordinary witnessed links, including distractor links. The graph methods share a root and the first three authorized vector seeds.

| Method | Selection | Charged to the context budget |
|---|---|---|
| Vector | Native authorized squared-L2 ranking, fill in rank order | Header and complete witnessed passage records |
| Ordinary k-hop | Rooted breadth-first search up to depth two, resolving frontier ties by seed position then node ID | Header, complete passages and each connecting edge with its proof |
| PPR + PCST | Native bidirectional traversal, weighted personalized PageRank and rooted PCST | Exact NDJSON returned by the engine, including every connector and proof |

The open tokenizer is the engine's versioned UTF-8 byte tokenizer. Each method has **800 context tokens** and **1,152 complete input prompt tokens**. The same instruction, question, effective date and framing count for all methods. If the prompt wrapper needs more space, all three share the reduced context limit. A reader can recount each actual input from the saved prompt in the JSONL. Ground truth, answers and hidden controls stay outside the prompt.

The paired-database check removes only synthetic hidden and expired lures. It compares the complete authorized vector ranking, passage records, witnessed edges, PCST status and context, byte for byte. An independent interval/policy oracle checks all candidate IDs at each business time. A privileged early-time positive control proves that both kinds of lure were actually ingested and retrievable. Endpoint, connectivity and evidence checks run on the final serialization.

The report publishes micro evidence precision (correct passages / all returned passages, including returns on unanswerable questions), micro evidence recall (correct / required passages), and supported coverage (all required evidence returned / answerable questions). Each ratio includes both counts. The public comparison pairs these outcomes with actual token use, irrespective of which retriever scores best.

## Optional local generation

Install a GGUF-compatible `llama-cpp-python` in the evaluation environment and supply a local model file explicitly.

~~~sh
python benches/run.py --suite qa --profile release --seed 42 --output results/v0.1-model --qa-model MODEL.gguf
~~~

The adapter runs one CPU thread, greedy decoding and a 96-token generation limit. It also checks the model's actual tokenizer against both input limits. Each run records the weight digest, binding version, parameters, raw completion, evidence citations, and per-question normalized exact match and token F1. The seed and tokenizer pin comparisons within a given backend/model build. We publish denominators for all prompts, invalid responses, abstentions and completed non-abstaining answers. The unsupported-answer proxy flags a non-abstaining answer when it differs from all gold aliases, lacks the complete gold citations, or cites anything outside its prompt. It measures this fixture's verifiable support. Open-ended human factuality judgments require a separate evaluation. Invalid JSON scores zero EM/F1 and is counted separately. Without a supplied local model the generation status is recorded as unmeasured.
