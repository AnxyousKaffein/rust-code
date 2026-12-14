//! Port of `AISDKNative.native` from `packages/core/src/aisdk-native.ts`: the AI SDK package
//! names that map onto bundled `@opencode/ai` entrypoints, host overrides, Mantle dispatch,
//! and the Azure chat shape.

pub(super) const SAP_AI_CORE_PACKAGES: [&str; 2] =
    ["@jerome-benoit/sap-ai-provider-v2", "@jerome-benoit/sap-ai-provider"];

const PACKAGES: [(&str, &str); 20] = [
    ("@ai-sdk/amazon-bedrock", "@opencode/ai/providers/amazon-bedrock"),
    ("@ai-sdk/alibaba", "@opencode/ai/providers/alibaba/chat"),
    ("@ai-sdk/anthropic", "@opencode/ai/providers/anthropic"),
    ("@ai-sdk/azure", "@opencode/ai/providers/azure/responses"),
    ("@ai-sdk/cerebras", "@opencode/ai/providers/cerebras"),
    ("@ai-sdk/cohere", "@opencode/ai/providers/cohere"),
    ("@ai-sdk/deepinfra", "@opencode/ai/providers/deepinfra"),
    ("@ai-sdk/google", "@opencode/ai/providers/google"),
    ("@ai-sdk/google-vertex", "@opencode/ai/providers/google-vertex"),
    ("@ai-sdk/google-vertex/anthropic", "@opencode/ai/providers/google-vertex/messages"),
    ("@ai-sdk/groq", "@opencode/ai/providers/groq"),
    ("@ai-sdk/mistral", "@opencode/ai/providers/mistral"),
    ("@ai-sdk/openai", "@opencode/ai/providers/openai"),
    ("@ai-sdk/openai-compatible", "@opencode/ai/providers/openai-compatible"),
    ("@ai-sdk/togetherai", "@opencode/ai/providers/togetherai"),
    ("@ai-sdk/xai", "@opencode/ai/providers/xai"),
    ("@ai-sdk/gateway", "@opencode/ai/providers/vercel-ai-gateway"),
    ("@openrouter/ai-sdk-provider", "@opencode/ai/providers/openrouter"),
    ("ai-gateway-provider", "@opencode/ai/providers/cloudflare-ai-gateway"),
    ("venice-ai-sdk-provider", "@opencode/ai/providers/venice"),
];

fn protocols(name: &str, npm: &str) -> Option<String> {
    match npm {
        "@ai-sdk/openai-compatible" => Some(format!("@opencode/ai/providers/{name}/chat")),
        "@ai-sdk/anthropic" => Some(format!("@opencode/ai/providers/{name}/messages")),
        "@ai-sdk/openai" => Some(format!("@opencode/ai/providers/{name}/responses")),
        _ => None,
    }
}

fn hosted(provider_id: &str, npm: &str) -> Option<String> {
    match provider_id {
        "alibaba"
        | "alibaba-cn"
        | "alibaba-coding-plan"
        | "alibaba-coding-plan-cn"
        | "alibaba-token-plan"
        | "alibaba-token-plan-cn" => protocols("alibaba", npm),
        "baseten" => match npm {
            "@ai-sdk/openai-compatible" => Some("@opencode/ai/providers/baseten".to_owned()),
            _ => None,
        },
        "cloudflare-ai-gateway" => match npm {
            "@ai-sdk/anthropic" | "@ai-sdk/openai" | "@ai-sdk/openai-compatible" | "ai-gateway-provider" => {
                Some("@opencode/ai/providers/cloudflare-ai-gateway".to_owned())
            }
            _ => None,
        },
        "cohere" => match npm {
            "@ai-sdk/openai-compatible" => Some("@opencode/ai/providers/cohere/chat".to_owned()),
            _ => None,
        },
        "cloudflare-workers-ai" => match npm {
            "@ai-sdk/openai-compatible" => Some("@opencode/ai/providers/cloudflare-workers-ai".to_owned()),
            _ => None,
        },
        "deepseek" => match npm {
            "@ai-sdk/openai-compatible" => Some("@opencode/ai/providers/deepseek".to_owned()),
            _ => None,
        },
        "digitalocean" => match npm {
            "@ai-sdk/openai-compatible" => Some("@opencode/ai/providers/digitalocean".to_owned()),
            _ => None,
        },
        "fireworks-ai" => match npm {
            "@ai-sdk/openai-compatible" => Some("@opencode/ai/providers/fireworks".to_owned()),
            _ => None,
        },
        "google-vertex" => match npm {
            "@ai-sdk/openai-compatible" => Some("@opencode/ai/providers/google-vertex/chat".to_owned()),
            "@ai-sdk/mistral" => Some("@opencode/ai/providers/google-vertex/mistral".to_owned()),
            _ => None,
        },
        "kimi-for-coding" => protocols("moonshot", npm),
        "meta" => protocols("meta", npm),
        "minimax" | "minimax-cn" | "minimax-coding-plan" | "minimax-cn-coding-plan" => protocols("minimax", npm),
        "moonshotai" | "moonshotai-cn" => protocols("moonshot", npm),
        "zai" | "zhipuai" => match npm {
            "@ai-sdk/openai-compatible" => Some("@opencode/ai/providers/zai/chat".to_owned()),
            _ => None,
        },
        "zai-coding-plan" | "zhipuai-coding-plan" => protocols("zai-coding-plan", npm),
        _ => None,
    }
}

// Mantle serves Claude only through Anthropic Messages and GPT-OSS only through Chat.
fn mantle(model_id: Option<&str>) -> String {
    match model_id {
        None => "@opencode/ai/providers/amazon-bedrock/mantle".to_owned(),
        Some(id) if id.contains("anthropic.") => "@opencode/ai/providers/amazon-bedrock/mantle/messages".to_owned(),
        Some(id) => {
            let shape = if id.contains("gpt-oss") { "chat" } else { "responses" };
            format!("@opencode/ai/providers/amazon-bedrock/mantle/{shape}")
        }
    }
}

/// TS `AISDKNative.native`. `shape` is the catalog protocol's shape (`responses` /
/// `completions`); settings are not consulted on the catalog route.
pub(super) fn native(npm: &str, provider_id: &str, model_id: Option<&str>, shape: Option<&str>) -> Option<String> {
    if let Some(host) = hosted(provider_id, npm) {
        return Some(host);
    }
    if npm == "@ai-sdk/amazon-bedrock/mantle" {
        return Some(mantle(model_id));
    }
    if npm == "@ai-sdk/azure" && shape == Some("completions") {
        return Some("@opencode/ai/providers/azure/chat".to_owned());
    }
    PACKAGES.iter().find(|(name, _)| *name == npm).map(|(_, mapped)| mapped.to_string())
}
