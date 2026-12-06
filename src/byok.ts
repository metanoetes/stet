export type CompleteFn = (context: string) => Promise<string>;

export type ByokFields = {
  endpoint: string;
  key: string;
  model: string;
};

export async function complete(fields: ByokFields, context: string): Promise<string> {
  if (!fields.endpoint.trim() || !fields.key.trim()) {
    throw new Error("endpoint and key are required");
  }
  const response = await fetch(fields.endpoint, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      Authorization: `Bearer ${fields.key}`,
    },
    body: JSON.stringify({
      model: fields.model,
      messages: [{ role: "user", content: context }],
    }),
  });
  if (!response.ok) {
    const snippet = await response.text().catch(() => "");
    throw new Error(
      `completion failed: ${response.status} ${response.statusText}${snippet ? ` ${snippet.slice(0, 120)}` : ""}`
    );
  }
  const json: unknown = await response.json();
  const choices = (json as { choices?: unknown }).choices;
  if (!Array.isArray(choices) || choices.length === 0) {
    throw new Error("completion failed: no choices");
  }
  const content = (choices[0] as { message?: { content?: unknown } })?.message?.content;
  if (typeof content !== "string") {
    throw new Error("completion failed: no message content");
  }
  return content;
}
