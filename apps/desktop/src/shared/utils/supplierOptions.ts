import type { Locale } from "../../i18n/runtime";
import { pluginText, type OverviewFilterModel, type OverviewFilterSupplier, type PluginDescriptor } from "../api";
import type { ModelSelectOption } from "../ui/ModelSelect";
import type { SupplierFilterOption } from "../ui/SupplierFilter";
import { historicalSupplierBrand, resolveSupplierIcon, type IconVisual } from "./providerIcons";

export function buildPluginLabelMap(plugins: PluginDescriptor[], locale: Locale): Map<string, string> {
  const labels = new Map<string, string>();
  for (const plugin of plugins) {
    for (const provider of plugin.providers) {
      const text = pluginText(provider.displayName, locale) || plugin.name;
      labels.set(`plugin://${plugin.id}/${provider.id}`, text);
    }
  }
  return labels;
}

export function buildSupplierFilterOptions(
  suppliers: OverviewFilterSupplier[],
  plugins: PluginDescriptor[],
  locale: Locale,
  providerIcons: ReadonlyMap<string, string | null>,
): SupplierFilterOption[] {
  const pluginLabels = buildPluginLabelMap(plugins, locale);
  return suppliers.map((supplier) => {
    const label = (supplier.source_kind === "plugin" ? pluginLabels.get(supplier.endpoint_key) : undefined)
      || historicalSupplierBrand(supplier)
      || supplier.label;
    const { icon, src } = resolveSupplierIcon(supplier, supplier.provider_id ? providerIcons.get(supplier.provider_id) : null);
    return {
      value: supplier.supplier_id,
      label,
      endpointKey: supplier.endpoint_key,
      active: supplier.active,
      iconSrc: src,
      icon,
    };
  });
}

export function buildModelFilterOptions(
  models: OverviewFilterModel[],
  plugins: PluginDescriptor[],
  locale: Locale,
  presentModel: (model: OverviewFilterModel) => IconVisual & { label: string } = (model) => ({ label: model.label, ...resolveSupplierIcon(model) }),
): ModelSelectOption[] {
  const pluginGroups = buildPluginLabelMap(plugins, locale);
  return models.map((item) => {
    const groupLabel = (item.source_kind === "plugin" ? pluginGroups.get(item.endpoint_key) : undefined) || item.group;
    const { label, icon, src } = presentModel(item);
    return {
      value: item.supplier_key,
      label: item.active ? label : t("{label}（历史）", { label }),
      group: { key: groupLabel, label: groupLabel },
      iconSrc: src,
      icon,
    };
  });
}
