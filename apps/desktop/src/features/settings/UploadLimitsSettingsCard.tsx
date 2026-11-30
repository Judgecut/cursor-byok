import { useEffect, useId, useState } from "react";
import { api, type UploadLimits } from "../../shared/api";
import { Button } from "../../shared/ui/Button";
import { FormField, TextInput } from "../../shared/ui/FormControls";
import { Switch } from "../../shared/ui/Switch";
import { TitledCard } from "../../shared/ui/TitledCard";
import { useMessage } from "../../shared/ui/message";
import styles from "./UploadLimitsSettingsCard.module.scss";

const MAX_MIB = 4_294_967_295;
type Draft = { enabled: boolean; threshold: string };

function toDraft(limits: UploadLimits): Draft
{
  return { enabled: limits.enabled, threshold: String(limits.threshold_mib) };
}

export function UploadLimitsSettingsCard()
{
  const message = useMessage();
  const formId = useId();
  const [saved, setSaved] = useState<UploadLimits | null>(null);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [saving, setSaving] = useState(false);
  useEffect(() =>
  {
    let disposed = false;
    void api.uploadLimits().then((limits) =>
    {
      if (disposed) return;
      setSaved(limits);
      setDraft(toDraft(limits));
    }).catch(() =>
    {
      if (!disposed) message(t("上传限额加载失败"));
    });
    return () => { disposed = true; };
  }, [message]);

  const canSave = saved && draft && !saving && (draft.enabled !== saved.enabled || draft.threshold !== String(saved.threshold_mib));

  async function save()
  {
    if (!draft || !canSave) return;
    const limits: UploadLimits = { enabled: draft.enabled, threshold_mib: Number(draft.threshold) };
    setSaving(true);
    try
    {
      const limitsAfterSave = await api.setUploadLimits(limits);
      setSaved(limitsAfterSave);
      setDraft(toDraft(limitsAfterSave));
      message(t("上传限额已保存"));
    }
    catch
    {
      message(t("上传限额保存失败"));
    }
    finally
    {
      setSaving(false);
    }
  }

  return <TitledCard title={t("上传限额")} action={<Button size="small" variant="primary" type="submit" form={formId} disabled={!canSave}>
    {saving ? t("保存中…") : t("保存")}
  </Button>}>
    <form id={formId} className={styles.content} onSubmit={(event) =>
    {
      event.preventDefault();
      void save();
    }}>
      <div className={styles.fields}>
        <div className={styles.toggle}>
          <span>{t("开启上传熔断")}</span>
          <Switch label={t("开启上传熔断")} checked={draft?.enabled ?? true} disabled={!draft || saving} onChange={(enabled) =>
          {
            setDraft((current) => current && ({ ...current, enabled }));
          }} />
        </div>
        <FormField label={t("每域名 1 分钟上传阈值（MiB）")}>
          <TextInput type="number" min={1} max={MAX_MIB} step={1} required disabled={!draft || saving} value={draft?.threshold ?? ""} onChange={(event) =>
          {
            const threshold = event.target.value;
            setDraft((current) => current && ({ ...current, threshold }));
          }} />
        </FormField>
      </div>
      <small>{t("同一域名在滚动 1 分钟内超过阈值时暂停上传 5 分钟。关闭熔断后继续记录流量和提示。")}</small>
    </form>
  </TitledCard>;
}
