"""Print the GPU's name and memory and do one short calculation."""

import os
import time

import torch

assert torch.cuda.is_available(), "no GPU on this runtime"
p = torch.cuda.get_device_properties(0)
print(f"GPU: {p.name}, {p.total_memory / 2**30:.1f} GiB")

a = torch.randn(4096, 4096, device="cuda")
torch.cuda.synchronize()
start = time.time()
for _ in range(20):
    b = a @ a
torch.cuda.synchronize()
rate = 20 * 2 * 4096**3 / (time.time() - start) / 1e12
line = f"20 matrix products of 4096x4096: {rate:.2f} TFLOP/s, checksum {b.trace().item():.3e}"
print(line)
with open(os.path.join(os.environ["CAI_OUT"], "result.txt"), "w") as f:
    f.write(f"{p.name}\n{line}\n")
