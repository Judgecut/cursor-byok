import deepseekIcon from "../assets/provider-icons/deepseek.svg";
import geminiIcon from "../assets/provider-icons/gemini.png";
import volcengineIcon from "../assets/provider-icons/huoshan.png";
import kimiIcon from "../assets/provider-icons/kimi.svg";
import minimaxIcon from "../assets/provider-icons/minimax.svg";
import mistralIcon from "../assets/provider-icons/mistral-color.svg";
import openrouterIcon from "../assets/provider-icons/openrouter.svg";
import qwenIcon from "../assets/provider-icons/qwen-color.svg";
import xaiIcon from "../assets/provider-icons/xai.svg";
import zhipuIcon from "../assets/provider-icons/zhipu.svg";
import type { OverviewFilterSupplier } from "../api";
import type { IconProps } from "../ui/Icon";
import { claudeIcon, flatColorOrganizationIcon, openAiIcon } from "../ui/icons";

export type IconVisual = Pick<IconProps, "icon" | "src">;

type ProviderIconPreset = {
  key: string;
  name: string;
  hosts: readonly string[];
  catalogIds: readonly string[];
  visual: IconVisual;
};

export const providerIconPresets = [
  { key: "openai", name: "OpenAI", hosts: ["api.openai.com"], catalogIds: ["openai"], visual: { icon: openAiIcon } },
  { key: "anthropic", name: "Anthropic (Claude)", hosts: ["api.anthropic.com"], catalogIds: ["anthropic", "google-vertex-anthropic"], visual: { icon: claudeIcon } },
  { key: "gemini", name: "Google Gemini", hosts: ["generativelanguage.googleapis.com"], catalogIds: ["google", "google-vertex"], visual: { src: geminiIcon } },
  { key: "deepseek", name: "DeepSeek", hosts: ["api.deepseek.com"], catalogIds: ["deepseek"], visual: { src: deepseekIcon } },
  { key: "kimi", name: "Kimi (Moonshot)", hosts: ["api.kimi.com", "api.moonshot.cn", "api.moonshot.ai"], catalogIds: ["moonshotai", "moonshotai-cn", "kimi-code-plan-cn", "kimi-code-plan-global"], visual: { src: kimiIcon } },
  { key: "zhipu", name: "智谱 GLM", hosts: ["open.bigmodel.cn", "api.z.ai"], catalogIds: ["zhipuai", "zhipuai-coding-plan", "zai", "zai-coding-plan"], visual: { src: zhipuIcon } },
  { key: "minimax", name: "MiniMax", hosts: ["api.minimaxi.com", "api.minimax.io"], catalogIds: ["minimax", "minimax-cn", "minimax-coding-plan", "minimax-cn-coding-plan"], visual: { src: minimaxIcon } },
  { key: "volcengine", name: "火山引擎", hosts: ["ark.cn-beijing.volces.com"], catalogIds: ["volcengine", "volcengine-coding-plan"], visual: { src: volcengineIcon } },
  { key: "qwen", name: "阿里云百炼", hosts: ["dashscope.aliyuncs.com", "dashscope-intl.aliyuncs.com", "dashscope-us.aliyuncs.com", "cn-hongkong.dashscope.aliyuncs.com"], catalogIds: ["alibaba", "alibaba-cn", "alibaba-coding-plan", "alibaba-coding-plan-cn", "alibaba-token-plan", "alibaba-token-plan-cn"], visual: { src: qwenIcon } },
  { key: "xai", name: "xAI", hosts: ["api.x.ai"], catalogIds: ["xai"], visual: { src: xaiIcon } },
  { key: "openrouter", name: "OpenRouter", hosts: ["openrouter.ai"], catalogIds: ["openrouter"], visual: { src: openrouterIcon } },
  { key: "mistral", name: "Mistral", hosts: ["api.mistral.ai"], catalogIds: ["mistral"], visual: { src: mistralIcon } },
] as const satisfies readonly ProviderIconPreset[];

export type ProviderIconKey = (typeof providerIconPresets)[number]["key"];

const PROVIDER_ICON_PNG_PREFIX = "data:image/png;base64,";

function presetForHost(baseUrl: string): ProviderIconPreset | undefined
{
  try
  {
    const url = new URL(baseUrl);
    if (url.protocol === "https:" || url.protocol === "http:")
    {
      return providerIconPresets.find((preset: ProviderIconPreset) => preset.hosts.includes(url.hostname));
    }
  }
  catch
  {
    // The address may be incomplete while editing.
  }
  return undefined;
}

export function findProviderIcon(icon: string | null, baseUrl = ""): { visual: IconVisual; name?: string } | undefined
{
  if (icon?.startsWith(PROVIDER_ICON_PNG_PREFIX))
  {
    return { visual: { src: icon } };
  }
  const preset = icon === null ? presetForHost(baseUrl) : providerIconPresets.find((candidate) => candidate.key === icon);
  return preset ? { visual: preset.visual, name: preset.name } : undefined;
}

export function findCatalogProviderIcon(catalogProviderId: string | null): IconVisual | undefined
{
  return catalogProviderId === null ? undefined : providerIconPresets.find((preset: ProviderIconPreset) => preset.catalogIds.includes(catalogProviderId))?.visual;
}

export function resolveProviderIcon(icon: string | null, baseUrl = ""): { visual: IconVisual; name?: string }
{
  return findProviderIcon(icon, baseUrl) ?? { visual: { icon: flatColorOrganizationIcon } };
}

export function resolveSupplierIcon({ endpoint_key, plugin_icon }: { endpoint_key: string; plugin_icon: string | null }, configuredIcon: string | null = null): IconVisual
{
  return plugin_icon ? { src: plugin_icon } : resolveProviderIcon(configuredIcon, endpoint_key).visual;
}

export function historicalSupplierBrand(supplier: Pick<OverviewFilterSupplier, "active" | "provider_id" | "source_kind" | "endpoint_key">): string | undefined
{
  if (supplier.active || supplier.provider_id || supplier.source_kind !== "builtin")
  {
    return undefined;
  }
  return presetForHost(supplier.endpoint_key)?.name;
}
