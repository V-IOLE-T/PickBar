import { useEffect, useMemo, useRef, useState, type MouseEvent } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { AlignLeft, Copy, GripVertical, Languages, Lightbulb, Search, Sparkles, Volume2, X } from 'lucide-react'
import { speakText, stopSpeaking } from '../lib/speech'
import { ALL_ACTIONS, AppConfig, SelectionPayload, applyResolvedTheme } from '../types'

const ACTION_ICON: Record<string, JSX.Element> = {
  translate: <Languages size={14} />,
  explain: <Lightbulb size={14} />,
  summarize: <AlignLeft size={14} />,
  search: <Search size={14} />,
  polish: <Sparkles size={14} />,
  speak: <Volume2 size={14} />,
  copy: <Copy size={14} />
}

const IS_MAC = typeof navigator !== 'undefined' && /Mac/.test(navigator.userAgent)

interface ToolbarPointPayload {
  x: number
  y: number
}

function findToolbarTargetAtPoint(x: number, y: number): string | null {
  if (!Number.isFinite(x) || !Number.isFinite(y) || x < 0 || y < 0) {
    return null
  }
  const direct = document.elementFromPoint(x, y)?.closest<HTMLElement>('[data-toolbar-id]')
  if (direct?.dataset.toolbarId) {
    return direct.dataset.toolbarId
  }

  const pill = document.querySelector<HTMLElement>('.toolbar-pill')
  if (!pill) return null
  const pillRect = pill.getBoundingClientRect()
  if (
    x < pillRect.left - 2 ||
    x > pillRect.right + 2 ||
    y < pillRect.top - 2 ||
    y > pillRect.bottom + 2
  ) {
    return null
  }

  const items = pill.querySelectorAll<HTMLElement>('[data-toolbar-id]')
  let bestId: string | null = null
  let bestDist = Number.POSITIVE_INFINITY
  items.forEach((el) => {
    const id = el.dataset.toolbarId
    if (!id) return
    const r = el.getBoundingClientRect()
    if (x >= r.left - 3 && x <= r.right + 3) {
      const cx = (r.left + r.right) * 0.5
      const dist = Math.abs(x - cx)
      if (dist < bestDist) {
        bestDist = dist
        bestId = id
      }
    }
  })
  return bestId
}

export function ToolbarView() {
  const [config, setConfig] = useState<AppConfig | null>(null)
  const [selection, setSelection] = useState<SelectionPayload | null>(null)
  const [speaking, setSpeaking] = useState(false)
  const [hoveredId, setHoveredId] = useState<string | null>(null)
  const gripRef = useRef<HTMLDivElement | null>(null)
  const lastDispatchAtRef = useRef<number>(0)
  const actionHandlerRef = useRef<(actionId: string) => Promise<void>>(async () => {})

  const closeToolbar = () => {
    setHoveredId(null)
    void invoke('hide_toolbar_window')
  }

  const handleAction = async (actionId: string) => {
    const now = performance.now()
    if (now - lastDispatchAtRef.current < 160) {
      return
    }
    lastDispatchAtRef.current = now

    const latest = (await invoke<SelectionPayload | null>('get_latest_selection').catch(() => null)) ?? selection
    if (latest) setSelection(latest)
    if (!latest?.text) return
    if (actionId === 'speak') {
      if (speaking) {
        stopSpeaking()
        setSpeaking(false)
      } else {
        speakText(latest.text, {
          onLoading: () => setSpeaking(true),
          onStart: () => setSpeaking(true),
          onEnd: () => setSpeaking(false)
        })
      }
      return
    }
    setHoveredId(null)
    await invoke('trigger_toolbar_action', {
      req: {
        action: actionId,
        text: latest.text,
        editable: latest.editable,
        fromToolbar: true
      }
    })
  }

  actionHandlerRef.current = handleAction

  useEffect(() => {
    document.body.className = 'view-transparent'
    const pullLatestSelection = () => {
      invoke<SelectionPayload | null>('get_latest_selection')
        .then((sel) => {
          if (sel) setSelection(sel)
        })
        .catch(() => {})
    }

    invoke<AppConfig>('get_config').then(setConfig)
    invoke<string>('get_effective_theme').then(applyResolvedTheme)
    pullLatestSelection()

    const unSel = listen<SelectionPayload>('toolbar:selection', (ev) => {
      setHoveredId(null)
      setSelection(ev.payload)
    })
    const unCfg = listen<AppConfig>('config:changed', (ev) => {
      setConfig(ev.payload)
    })
    const unTheme = listen<string>('theme:resolved', (ev) => {
      applyResolvedTheme(ev.payload)
    })
    const unCursor = listen<ToolbarPointPayload>('toolbar:cursor', (ev) => {
      const { x, y } = ev.payload
      if (x < 0 || y < 0) {
        setHoveredId(null)
        return
      }
      setHoveredId(findToolbarTargetAtPoint(x, y))
    })
    const unNativeClick = listen<ToolbarPointPayload>('toolbar:native-click', (ev) => {
      const targetId = findToolbarTargetAtPoint(ev.payload.x, ev.payload.y)
      if (!targetId || targetId === '__grip__') {
        return
      }
      if (targetId === '__close__') {
        closeToolbar()
        return
      }
      void actionHandlerRef.current(targetId)
    })

    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        closeToolbar()
      }
    }
    const onVis = () => {
      if (!document.hidden) pullLatestSelection()
    }
    window.addEventListener('keydown', onKey)
    window.addEventListener('focus', pullLatestSelection)
    document.addEventListener('visibilitychange', onVis)

    return () => {
      unSel.then((f) => f())
      unCfg.then((f) => f())
      unTheme.then((f) => f())
      unCursor.then((f) => f())
      unNativeClick.then((f) => f())
      window.removeEventListener('keydown', onKey)
      window.removeEventListener('focus', pullLatestSelection)
      document.removeEventListener('visibilitychange', onVis)
    }
  }, [])

  // Always keep toolbar buttons in a fixed, predictable order with zero
  // unexpected shifts or pre-highlighted options when appearing.
  const actions = useMemo(() => {
    const enabled = config?.enabledActions ?? ['translate', 'explain', 'summarize', 'polish', 'copy']
    return ALL_ACTIONS.filter((a) => enabled.includes(a.id))
  }, [config])

  // Report the drag grip rectangle to the macOS native event monitor so
  // dragging starts synchronously on the very first mouse-down.
  useEffect(() => {
    if (!IS_MAC) return
    const report = () => {
      const el = gripRef.current
      if (!el) return
      let x = 0
      let y = 0
      let node: HTMLElement | null = el
      while (node) {
        x += node.offsetLeft
        y += node.offsetTop
        node = node.offsetParent as HTMLElement | null
      }
      void invoke('set_toolbar_drag_region', {
        x,
        y,
        width: el.offsetWidth,
        height: el.offsetHeight
      }).catch(() => {})
    }
    report()
    const ro = new ResizeObserver(report)
    ro.observe(document.documentElement)
    if (gripRef.current) ro.observe(gripRef.current)
    const raf = requestAnimationFrame(report)
    const settle = window.setTimeout(report, 180)
    return () => {
      ro.disconnect()
      cancelAnimationFrame(raf)
      window.clearTimeout(settle)
    }
  }, [actions.length])

  const handleDragStart = (e: MouseEvent<HTMLDivElement>) => {
    if (e.button !== 0) return
    e.preventDefault()
    if (IS_MAC) return
    void getCurrentWindow().startDragging()
  }

  return (
    <div
      className="toolbar-shell"
      onMouseLeave={() => {
        if (!IS_MAC) setHoveredId(null)
      }}
    >
      <div className="toolbar-pill" role="toolbar" aria-label="轻划工具栏">
        <div
          ref={gripRef}
          data-toolbar-id="__grip__"
          className={`toolbar-grip ${hoveredId === '__grip__' ? 'hovered' : ''}`}
          role="button"
          aria-label="拖动工具栏"
          title="按住拖动"
          onMouseEnter={() => setHoveredId('__grip__')}
          onMouseLeave={() => setHoveredId((cur) => (cur === '__grip__' ? null : cur))}
          onMouseDown={handleDragStart}
        >
          <GripVertical size={14} />
        </div>
        {actions.map((act) => (
          <button
            key={act.id}
            type="button"
            data-toolbar-id={act.id}
            className={`toolbar-btn ${hoveredId === act.id ? 'hovered' : ''}`}
            onMouseEnter={() => setHoveredId(act.id)}
            onMouseLeave={() => setHoveredId((cur) => (cur === act.id ? null : cur))}
            onMouseDown={(e) => {
              e.preventDefault()
              if (!IS_MAC && e.button === 0) {
                void handleAction(act.id)
              }
            }}
            onClick={() => void handleAction(act.id)}
            title={act.label}
          >
            {ACTION_ICON[act.id]}
            <span>{act.shortLabel}</span>
          </button>
        ))}
        <span className="toolbar-divider" />
        <button
          type="button"
          data-toolbar-id="__close__"
          className={`toolbar-close ${hoveredId === '__close__' ? 'hovered' : ''}`}
          onMouseEnter={() => setHoveredId('__close__')}
          onMouseLeave={() => setHoveredId((cur) => (cur === '__close__' ? null : cur))}
          onMouseDown={(e) => {
            e.preventDefault()
            if (!IS_MAC && e.button === 0) {
              closeToolbar()
            }
          }}
          onClick={closeToolbar}
          title="关闭"
        >
          <X size={13} />
        </button>
      </div>
    </div>
  )
}
