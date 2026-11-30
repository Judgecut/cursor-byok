import { useState } from "react";
import { canRestartCursor } from "../../shared/native/appLifecycle";
import { appStore, useAppStore } from "../../shared/store/appStore";
import { Button } from "../../shared/ui/Button";
import controls from "../../shared/ui/Controls.module.scss";
import { Icon } from "../../shared/ui/Icon";
import { refreshIcon } from "../../shared/ui/icons";
import { useMessage } from "../../shared/ui/message";
import styles from "./HomePage.module.scss";

export function RestartCursorButton({ animate }: { animate: boolean })
{
  const { cursorBusy } = useAppStore();
  const showMessage = useMessage();
  const [restarting, setRestarting] = useState(false);

  if (!canRestartCursor()) return null;

  async function restart()
  {
    setRestarting(true);
    try
    {
      if (await appStore.restartCursor())
      {
        showMessage(t("已启动 Cursor"));
      }
    }
    finally
    {
      setRestarting(false);
    }
  }

  return <Button size="small" className={styles.restartCursor} disabled={cursorBusy || restarting} onClick={() => void restart()}>
    <Icon icon={refreshIcon} size="1.1em" className={animate && restarting ? controls.spin : undefined} />
    {restarting ? t("正在重启 Cursor…") : t("重启 Cursor")}
  </Button>;
}
