# vLLM

模型服務由環境自備。模型名稱預設是 `qwen4`，與 `ansible/group_vars/all/main.yml` 的 `vllm_model` 相同。

```yaml
services:
  vllm:
    image: ${VLLM_IMAGE:?}
    restart: unless-stopped
    ipc: host
    ports:
      - "8000:8000"
    volumes:
      - ${MODEL_DIR:?}:/model:ro
    environment:
      HF_HUB_OFFLINE: "1"
    command:
      - --model=/model
      - --served-model-name=qwen4
      - --enable-auto-tool-choice
      - --tool-call-parser=qwen4
      - --reasoning-parser=qwen4
      - --max-model-len=65536
      - --enable-prefix-caching
      - --kv-cache-dtype=fp8
      - --max-num-seqs=10
    deploy:
      resources:
        reservations:
          devices:
            - { driver: nvidia, count: all, capabilities: [gpu] }
```

| 項目 | 說明 |
| :--- | :--- |
| `VLLM_IMAGE` | 必須是含 `qwen4` parser 的版本；v0.35.0 沒有，會無法啟動 |
| `--served-model-name` | 與 `vllm_model` 相同 |
| `--enable-auto-tool-choice`、`--tool-call-parser` | 缺少或不符時，模型把工具呼叫寫成一般文字，client 不會執行 |
| `--max-model-len` | 至少 65536（Hermes 要求 64k 以上） |
| `--enable-prefix-caching` | 工具清單與 Skill 每個 session 相同，只算一次，多個 session 共用 |
| `--kv-cache-dtype=fp8` | KV cache 用量減半，可容納更多併發 session；GPU 不支援時移除 |
| `--max-num-seqs` | 同時處理的 session 數上限；KV 不足時 vLLM 會暫停 session 重算，調低此值或 es-mcp 的 `max_output_chars`，見 [docs/real-env-adaptation.md](../../docs/real-env-adaptation.md) 第 7 節 |
| `--api-key` | 選用；設定後填入 `secrets.yml` 的 `vllm_api_key` |

驗證：playbook 執行的 `scripts/verify-offline.sh` 第 7 步。
