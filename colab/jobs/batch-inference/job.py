"""Run an open model over a whole file of tasks, offline (no server, no port).

In the job folder: requirements.txt (hash-locked) and, handed in with --with,
tasks.jsonl and model.json. Without them: sample-tasks.jsonl (30 invented tasks)
and the model in models/ that fits the GPU.
tasks.jsonl lines: {"id", "prompt", "max_tokens", "system"?, "check"?}
Out ($CAI_OUT): answers.jsonl (one line per answered task, written as it comes)
and summary.json. Tasks already in answers.jsonl are not run again.
CAI_ENGINE=fake replaces the model with an echo, for the tests.
"""

import asyncio
import json
import os
import subprocess
import sys
import time

OUT = os.environ.get("CAI_OUT", "out")
VENV = "/content/engine"


def hand_over(kind, name, data):
    # The leading newline keeps the marker at the start of a line.
    print(f"\nCAI-{kind} {name} {json.dumps(data)}", flush=True)


def read_lines(path):
    """Parse a JSONL file, skipping a line cut in the middle."""
    rows = []
    if os.path.exists(path):
        with open(path, encoding="utf-8") as f:
            for line in f:
                try:
                    rows.append(json.loads(line))
                except ValueError:
                    pass
    return rows


def read_tasks(path):
    tasks = read_lines(path)
    with open(path, encoding="utf-8") as f:
        if len(tasks) != sum(1 for line in f if line.strip()):
            sys.exit("tasks.jsonl has a line that is not JSON")
    ids = [t["id"] for t in tasks]
    if len(ids) != len(set(ids)):
        sys.exit("tasks.jsonl has duplicate ids")
    for t in tasks:
        if not isinstance(t["prompt"], str) or int(t["max_tokens"]) < 1:
            sys.exit(f"task {t['id']}: bad prompt or max_tokens")
    return tasks


def passes(check, answer):
    """True or False for the simple automatic check of one answer."""
    kind = check["type"]
    text = answer.strip()
    if kind == "equals":
        return text.strip(" .\"'*`").lower() == check["value"].lower()
    if kind == "contains":
        return (all(v.lower() in text.lower() for v in check["values"])
                and len(text.split()) <= check["max_words"])
    body = text
    if "```" in text:  # take the first fenced block
        body = text.split("```")[1].partition("\n")[2]
    if kind == "json":
        try:
            return json.loads(body) == check["value"]
        except ValueError:
            return False
    if kind == "python":  # runs model-written code: on the throwaway runtime only
        try:
            return subprocess.run(
                [sys.executable, "-I", "-c", body + "\n" + check["tests"]],
                capture_output=True, timeout=5, stdin=subprocess.DEVNULL).returncode == 0
        except subprocess.TimeoutExpired:
            return False
    raise ValueError(f"unknown check {kind}")


def gpu_info():
    row = subprocess.run(
        ["nvidia-smi", "--query-gpu=name,memory.total,compute_cap", "--format=csv,noheader,nounits"],
        capture_output=True, text=True, check=True, timeout=60).stdout.splitlines()[0]
    name, mib, cap = (part.strip() for part in row.split(","))
    return name, int(mib) / 1024, float(cap)


def install_engine():
    """Install the pinned engine in its own environment and restart inside it."""
    start = time.time()
    python = f"{VENV}/bin/python"
    subprocess.run([sys.executable, "-m", "pip", "install", "-q", "uv"], check=True)
    subprocess.run(["uv", "venv", "-q", "--allow-existing", "--python", "3.12", VENV], check=True)
    subprocess.run(["uv", "pip", "sync", "-q", "--require-hashes", "--python", python,
                    "requirements.txt"], check=True)
    env = dict(os.environ, CAI_SETUP_SECONDS=str(time.time() - start),
               HF_HUB_DISABLE_IMPLICIT_TOKEN="1")
    for name in ("PYTHONPATH", "MPLBACKEND", "HF_TOKEN"):
        env.pop(name, None)
    print(f"engine installed in {time.time() - start:.0f} s", flush=True)
    os.execve(python, [python, "-u", os.path.abspath(__file__)], env)


class FakeEngine:
    async def load(self, config, dtype):
        pass

    async def answer(self, task):
        await asyncio.sleep(float(os.environ.get("CAI_FAKE_DELAY", "0")))
        if task["id"].startswith("fail"):
            raise RuntimeError("fake failure")
        return "fake answer to " + task["id"], "stop", len(task["prompt"].split()), 4

    def close(self):
        pass


class VllmEngine:
    async def load(self, config, dtype):
        from vllm import AsyncEngineArgs
        from vllm.v1.engine.async_llm import AsyncLLM
        self.thinking = config.get("thinking", False)
        self.engine = AsyncLLM.from_engine_args(AsyncEngineArgs(
            model=config["model"], revision=config["revision"],
            tokenizer_revision=config["revision"], dtype=dtype,
            max_model_len=config["max_model_len"], gpu_memory_utilization=0.92,
            language_model_only=True, disable_log_stats=True))
        self.tokenizer = self.engine.get_tokenizer()

    async def answer(self, task):
        from vllm import SamplingParams
        messages = [{"role": "user", "content": task["prompt"]}]
        if task.get("system"):
            messages.insert(0, {"role": "system", "content": task["system"]})
        ids = self.tokenizer.apply_chat_template(
            messages, tokenize=True, add_generation_prompt=True, return_dict=False,
            enable_thinking=self.thinking)
        params = SamplingParams(temperature=0, max_tokens=int(task["max_tokens"]))
        final = None
        async for output in self.engine.generate(
                {"prompt_token_ids": ids}, params, request_id=task["id"]):
            final = output
        choice = final.outputs[0]
        return choice.text, choice.finish_reason, len(ids), len(choice.token_ids)

    def close(self):
        self.engine.shutdown()


async def run(config, tasks, gpu, engine, dtype):
    os.makedirs(OUT, exist_ok=True)
    path = os.path.join(OUT, "answers.jsonl")
    done = {row["id"] for row in read_lines(path)}
    todo = [t for t in tasks if t["id"] not in done]
    summary = {
        "model": config["model"], "revision": config["revision"], "gpu": gpu,
        "setup_seconds": round(float(os.environ.get("CAI_SETUP_SECONDS", "0")), 1),
        "load_seconds": 0.0, "run_seconds": 0.0, "tasks": len(tasks),
        "done_before": len(tasks) - len(todo), "answered": 0, "tokens_in": 0,
        "tokens_out": 0, "tokens_in_per_s": 0.0, "tokens_out_per_s": 0.0,
        "failed": [], "complete": False,
    }

    def save():
        with open(os.path.join(OUT, "summary.json"), "w") as f:
            json.dump(summary, f)
        hand_over("WRITE", "summary.json", summary)

    if not todo:
        summary["complete"] = True
        save()
        return 0
    print(f"{len(todo)} tasks to run, {len(done)} already answered", flush=True)
    start = time.time()
    await engine.load(config, dtype)
    summary["load_seconds"] = round(time.time() - start, 1)
    save()

    start = time.time()
    limit = asyncio.Semaphore(config.get("concurrency", 256))

    # A file cut in the middle of a line gets its newline before we append.
    if os.path.exists(path) and os.path.getsize(path):
        with open(path, "rb+") as f:
            f.seek(-1, os.SEEK_END)
            if f.read(1) != b"\n":
                f.write(b"\n")

    with open(path, "a", encoding="utf-8") as answers:
        def count():
            seconds = max(time.time() - start, 1e-9)
            summary.update(run_seconds=round(seconds, 2),
                           tokens_in_per_s=round(summary["tokens_in"] / seconds, 1),
                           tokens_out_per_s=round(summary["tokens_out"] / seconds, 1))

        async def one(task):
            async with limit:
                try:
                    text, reason, tokens_in, tokens_out = await engine.answer(task)
                    row = {"id": task["id"], "answer": text, "finish_reason": reason,
                           "tokens_in": tokens_in, "tokens_out": tokens_out}
                    if "check" in task:
                        row["pass"] = await asyncio.to_thread(passes, task["check"], text)
                except Exception as error:
                    summary["failed"].append(
                        {"id": task["id"], "error": f"{type(error).__name__}: {error}"[:200]})
                    return
                answers.write(json.dumps(row) + "\n")
                answers.flush()
                hand_over("KEEP", "answers.jsonl", row)
                summary["answered"] += 1
                summary["tokens_in"] += tokens_in
                summary["tokens_out"] += tokens_out

        async def report():
            while True:
                await asyncio.sleep(5)
                count()
                save()

        reporter = asyncio.create_task(report())
        try:
            await asyncio.gather(*(one(t) for t in todo))
        finally:
            reporter.cancel()
            count()
            summary["complete"] = summary["answered"] == len(todo)
            save()
    engine.close()
    return 0 if summary["complete"] else 1


def main():
    fake = os.environ.get("CAI_ENGINE") == "fake"
    name, gib, cap = ("fake GPU", 16, 7.5) if fake else gpu_info()
    print(f"GPU: {name}, {gib:.1f} GiB", flush=True)
    path = "model.json"
    if not os.path.exists(path):
        path = f"models/{'gemma-4-12b' if gib < 21 else 'qwen3.8-27b'}.json"
    with open(path) as f:
        config = json.load(f)
    path = "tasks.jsonl"
    if not os.path.exists(path):
        print("no tasks.jsonl handed in: running the 30 sample tasks", flush=True)
        path = "sample-tasks.jsonl"
    tasks = read_tasks(path)
    if fake:
        return asyncio.run(run(config, tasks, name, FakeEngine(), "auto"))
    if gib < config["min_gpu_gib"]:
        sys.exit(f"{config['model']} needs {config['min_gpu_gib']} GiB, got {name}")
    if not os.environ.get("CAI_SETUP_SECONDS"):
        install_engine()
    # Turing (T4) has no bfloat16.
    return asyncio.run(run(config, tasks, name, VllmEngine(), "float16" if cap < 8 else "auto"))


if __name__ == "__main__":
    sys.exit(main())
