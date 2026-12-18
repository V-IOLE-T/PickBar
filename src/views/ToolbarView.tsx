import { useEffect, useMemo, useState, type MouseEvent } from 'react'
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

export function ToolbarView() {
  const [config, setConfig] = useState<AppConfig | null>(null)
  const [selection, setSelection] = useState<SelectionPayload | null>(null)
  const [speaking, setSpeaking] = useState(false)

  useEffect(() => {
    document.body.className = 'view-transparent'
    invoke<AppConfig>('get_config').then(setConfig)
    invoke<string>('get_effective_theme').then(applyResolvedTheme)
    invoke<SelectionPayload | null>('get_latest_selection').then((sel) => {
      if (sel) setSelection(sel)
    })

    const unSel = listen<SelectionPayload>('toolbar:selection', (ev) => {
      setSelection(ev.payload)
    })
    const unCfg = listen<AppConfig>('config:changed', (ev) => {
      setConfig(ev.payload)
    })
    const unTheme = listen<string>('theme:resolved', (ev) => {
      applyResolvedTheme(ev.payload)
    })

    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        void invoke('hide_toolbar_window')
      }
    }
    window.addEventListener('keydown', onKey)

    return () => {
      unSel.then((f) => f())
      unCfg.then((f) => f())
      unTheme.then((f) => f())
      window.removeEventListener('keydown', onKey)
    }
  }, [])

  const actions = useMemo(() => {
    const enabled = config?.enabledActions ?? ['translate', 'explain', 'summarize', 'polish', 'copy']
    const list = ALL_ACTIONS.filter((a) => enabled.includes(a.id))
    // In editable inputs (like Doubao edit mode), prioritize Polish & Translate up front
    if (selection?.editable) {
      const priority = ['polish', 'translate']
      return [...list].sort((a, b) => {
        const pa = priority.indexOf(a.id)
        const pb = priority.indexOf(b.id)
        if (pa === -1 && pb === -1) return 0
        if (pa === -1) return 1
        if (pb === -1) return -1
        return pa - pb
      })
    }
    return list
  }, [config, selection?.editable])

  // Let the OS move the toolbar window natively (temporary: the next selection
  // repositions it near the cursor again). Native drag keeps smooth 1:1 tracking
  // on both macOS and Windows and works without stealing focus from the app.
  const handleDragStart = (e: MouseEvent<HTMLDivElement>) => {
    if (e.button !== 0) return
    e.preventDefault()
    void getCurrentWindow().startDragging()
  }

  const handleAction = async (actionId: string) => {
    if (!selection?.text) return
    if (actionId === 'speak') {
      if (speaking) {
        stopSpeaking()
        setSpeaking(false)
      } else {
        speakText(selection.text, {
          onLoading: () => setSpeaking(true),
          onStart: () => setSpeaking(true),
          onEnd: () => setSpeaking(false)
        })
      }
      return
    }
    await invoke('trigger_toolbar_action', {
      req: {
        action: actionId,
        text: selection.text,
        editable: selection.editable
      }
    })
  }

  return (
    <div className="toolbar-shell">
      <div className="toolbar-pill" role="toolbar" aria-label="轻划工具栏">
        <div
          className="toolbar-grip"
          role="button"
          aria-label="拖动工具栏"
          title="按住拖动"
          onMouseDown={handleDragStart}
        >
          <GripVertical size={14} />
        </div>
        {actions.map((act, idx) => {
          const isFeatured =
            (selection?.editable && act.id === 'polish') ||
            (!selection?.editable && idx === 0 && act.id === 'translate')
          return (
            <button
              key={act.id}
              type="button"
              className={`toolbar-btn ${isFeatured ? 'featured' : ''}`}
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => void handleAction(act.id)}
              title={act.label}
            >
              {ACTION_ICON[act.id]}
              <span>{act.shortLabel}</span>
            </button>
          )
        })}
        <span className="toolbar-divider" />
        <button
          type="button"
          className="toolbar-close"
          onMouseDown={(e) => e.preventDefault()}
          onClick={() => void invoke('hide_toolbar_window')}
          title="关闭"
        >
          <X size={13} />
        </button>
      </div>
    </div>
  )
}
