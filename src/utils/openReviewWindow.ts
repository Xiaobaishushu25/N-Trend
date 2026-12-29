import { WebviewWindow } from "@tauri-apps/api/webviewWindow"
import { isTauri } from "@tauri-apps/api/core"
import { emitTo } from "@tauri-apps/api/event"
import { isNativeMobile, usePlatform } from './platform'
import router from '../router'

export type ReviewWindowTab = 'strategy' | 'overview' | 'signals' | 'tickets' | 'instances' | 'models'

async function showAndFocusWindow(label: string): Promise<boolean> {
  try {
    const window = await WebviewWindow.getByLabel(label)
    if (window != null) {
      await window.show()
      await window.unminimize()
      await window.setFocus()
      return true
    }
  } catch {}
  return false
}

function reviewUrl(tab?: ReviewWindowTab) {
  return tab && tab !== 'strategy' ? `/#/review?tab=${tab}` : "/#/review"
}

/**
 * 复盘中心是唯一复盘窗口。旧「量化复盘工作台」入口传 tickets，
 * 已打开的窗口通过 review-tab 事件切换页签，避免再开第二个窗口。
 */
export async function openReviewWindow(tab?: ReviewWindowTab) {
  const { isMobile } = usePlatform()
  if (isNativeMobile || isMobile.value || !isTauri()) {
    void router.push({ name: 'review', query: tab && tab !== 'strategy' ? { tab } : {} })
    return
  }
  try {
    if (await showAndFocusWindow("review")) {
      if (tab) {
        await emitTo("review", "review-tab", { tab }).catch(() => {})
      }
      return
    }
    const webview = new WebviewWindow("review", {
      url: reviewUrl(tab),
      title: "复盘中心",
      width: 1280,
      height: 820,
      minWidth: 960,
      minHeight: 640,
      resizable: true,
      decorations: false,
      dragDropEnabled: false,
      visible: false,
    })
    await webview.once("tauri://created", async () => {
      await webview.show()
      await webview.setFocus()
    })
  } catch (e) {
    console.warn("打开复盘独立窗口失败，回退至内嵌路由跳转:", e)
    void router.push({ name: 'review', query: tab && tab !== 'strategy' ? { tab } : {} })
  }
}
