import { useMemo } from "react";
import { useAppStore } from "../store/appStore";
import { findCatalogProviderIcon, type IconVisual } from "./providerIcons";

/** Resolves a model's creator icon from the pricing views; unknown models have no icon. */
export function useModelIcon(): (modelId: string) => IconVisual | undefined
{
  const { pricingModels } = useAppStore();
  return useMemo(() =>
  {
    const creators = new Map(pricingModels.map((item) => [item.model_id, item.creator_provider_id]));
    return (modelId: string) => findCatalogProviderIcon(creators.get(modelId) ?? null);
  }, [pricingModels]);
}
