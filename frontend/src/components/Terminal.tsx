import { useEffect, useRef } from 'react';
import { Terminal as XTerm } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import { WebLinksAddon } from '@xterm/addon-web-links';
import '@xterm/xterm/css/xterm.css';
import { useTheme } from '../context/ThemeContext';
import { useFeatureSettings } from '../context/FeatureSettingsContext';
import { getDesktopWebSocketBase, isDesktopRuntime, refreshDesktopBackendPortFromSidecar } from '../utils/desktopBridge';
import { getAppThemeTerminalPalette, resolveTerminalThemePreset } from '../utils/themePresets';

interface TerminalProps {
  podName: string;
  namespace: string;
  containerName?: string;
  initialCommand?: string;
  /** When false, the terminal tab is hidden — refit/focus when it becomes true again. */
  isActive?: boolean;
}

function toTerminalFontFamily(fontName: string): string {
  const normalized = fontName.trim();
  if (!normalized || normalized === 'Meslo Nerd Font') {
    return '"MesloLGM Nerd Font", "MesloLGL Nerd Font", "JetBrainsMono Nerd Font", "JetBrains Mono", "Fira Code", "SF Mono", Menlo, Monaco, Consolas, "Liberation Mono", "Courier New", monospace';
  }
  if (normalized === 'JetBrainsMono Nerd Font') {
    return '"JetBrainsMono Nerd Font", "JetBrains Mono", "Fira Code", "SF Mono", Menlo, Monaco, Consolas, "Liberation Mono", "Courier New", monospace';
  }
  return `"${normalized}", "JetBrainsMono Nerd Font", "JetBrains Mono", "Fira Code", "SF Mono", Menlo, Monaco, Consolas, "Liberation Mono", "Courier New", monospace`;
}

export const Terminal = ({ podName, namespace, containerName, initialCommand, isActive = true }: TerminalProps) => {
  const terminalRef = useRef<HTMLDivElement>(null);
  const xtermRef = useRef<XTerm | null>(null);
  const wsRef = useRef<WebSocket | null>(null);
  const fitAddonRef = useRef<FitAddon | null>(null);
  const lastSentDimensionsRef = useRef<{ cols: number; rows: number } | null>(null);
  const resizeTimeoutRef = useRef<number | null>(null);
  const disconnectedHintShownRef = useRef(false);
  const theme = useTheme();
  const { settings } = useFeatureSettings();
  
  // Store settings in refs so the effect doesn't depend on them
  const settingsRef = useRef(settings);
  settingsRef.current = settings;
  const themeRef = useRef(theme);
  themeRef.current = theme;

  const sendResize = () => {
    const ws = wsRef.current;
    const xterm = xtermRef.current;

    if (!ws || !xterm || ws.readyState !== WebSocket.OPEN) {
      return;
    }

    const current = { cols: xterm.cols, rows: xterm.rows };
    const last = lastSentDimensionsRef.current;

    // Only send if dimensions have actually changed
    if (last && last.cols === current.cols && last.rows === current.rows) {
      return;
    }

    lastSentDimensionsRef.current = current;
    ws.send(
      JSON.stringify({
        type: 'resize',
        rows: xterm.rows,
        cols: xterm.cols,
      })
    );
  };

  const handleResize = () => {
    if (resizeTimeoutRef.current) {
      window.clearTimeout(resizeTimeoutRef.current);
    }
    
    resizeTimeoutRef.current = window.setTimeout(() => {
      if (fitAddonRef.current && xtermRef.current && terminalRef.current && terminalRef.current.offsetWidth > 0) {
        try {
          fitAddonRef.current.fit();
          sendResize();
        } catch (error) {
          console.error('Error during terminal resize:', error);
        }
      }
    }, 50);
  };

  useEffect(() => {
    if (!terminalRef.current) return;

    // Get current settings from refs
    const currentSettings = settingsRef.current;
    const currentTheme = themeRef.current;
    
    const terminalThemeDark = currentSettings.terminal.theme === 'auto'
      ? !!currentTheme?.isDark
      : currentSettings.terminal.theme === 'dark';
    
    // When theme is 'auto', use the app theme palette for consistency
    // Otherwise, use the custom terminal theme preset
    const terminalPalette = currentSettings.terminal.theme === 'auto'
      ? getAppThemeTerminalPalette(currentSettings.generalThemePreset, terminalThemeDark ? 'dark' : 'light')
      : resolveTerminalThemePreset(currentSettings.terminalThemePreset, terminalThemeDark ? 'dark' : 'light');
    
    const terminalFontFamily = toTerminalFontFamily(currentSettings.terminal.fontName);

    // Create terminal instance
    const xterm = new XTerm({
      cursorBlink: true,
      fontSize: currentSettings.terminal.fontSize,
      fontFamily: terminalFontFamily,
      allowProposedApi: true,
      convertEol: true,
      rows: 30,
      cols: 120,
      scrollback: 1000,
      theme: terminalPalette,
    });

    // Add fit addon (can be loaded before open)
    const fitAddon = new FitAddon();
    xterm.loadAddon(fitAddon);

    // Wait for container to have stable dimensions before opening terminal.
    // Guard with cancellation flags so stale rAF callbacks cannot open disposed terminals.
    let lastWidth = 0;
    let stableCount = 0;
    let cancelled = false;
    let opened = false;
    let stableWidthRafId: number | null = null;

    const waitForStableWidth = () => {
      if (cancelled || opened) return;

      const currentWidth = terminalRef.current?.offsetWidth || 0;
      if (currentWidth > 0 && currentWidth === lastWidth) {
        stableCount++;
        if (stableCount >= 2) {
          // Width is stable, open terminal
          openTerminal();
          return;
        }
      } else {
        stableCount = 0;
        lastWidth = currentWidth;
      }
      stableWidthRafId = requestAnimationFrame(waitForStableWidth);
    };

    const openTerminal = () => {
      if (cancelled || opened || !terminalRef.current) return;
      opened = true;
      
      // Open terminal in DOM
      xterm.open(terminalRef.current);
      
      // Load web links addon after open; if addon internals mismatch, keep terminal usable.
      try {
        const webLinksAddon = new WebLinksAddon();
        xterm.loadAddon(webLinksAddon);
      } catch (error) {
        console.warn('WebLinksAddon failed to load; continuing without clickable links.', error);
      }
      
      // Force viewport background to match theme (xterm doesn't always set this correctly)
      const viewport = terminalRef.current.querySelector('.xterm-viewport') as HTMLElement | null;
      if (viewport && terminalPalette.background) {
        viewport.style.backgroundColor = terminalPalette.background;
      }
      
      // Fit immediately after open
      try {
        fitAddon.fit();
      } catch (e) {
        // ignore
      }
      
      xterm.focus();
    };

    // Start waiting for stable width
    waitForStableWidth();
    
    xtermRef.current = xterm;
    fitAddonRef.current = fitAddon;

    // Fit terminal to container size
    const doFit = () => {
      if (fitAddonRef.current && terminalRef.current && terminalRef.current.offsetWidth > 0) {
        try {
          fitAddonRef.current.fit();
        } catch (e) {
          // ignore fit errors
        }
      }
    };

    let sawShellOutput = false;
    let connectionAttempt = 0;
    let hasConnectedOnce = false;
    let reconnectTimer: number | null = null;
    let idlePromptTimer: number | null = null;

    const nudgePromptIfIdle = () => {
      // Host zsh prints its own prompt. An extra newline submits a blank
      // command and draws the prompt a second time.
      if (namespace === 'host') return;
      const currentWs = wsRef.current;
      if (currentWs?.readyState === WebSocket.OPEN && !sawShellOutput) {
        currentWs.send('\n');
      }
    };

    const buildExecWsUrl = () => {
      const wsBase = isDesktopRuntime()
        ? getDesktopWebSocketBase()
        : `${window.location.protocol === 'https:' ? 'wss:' : 'ws:'}//${window.location.host}`;
      return `${wsBase}/api/exec?namespace=${encodeURIComponent(
        namespace
      )}&pod=${encodeURIComponent(podName)}${containerName ? `&container=${encodeURIComponent(containerName)}` : ''}`;
    };

    const connectSocket = async () => {
      if (cancelled) return;

      if (isDesktopRuntime()) {
        await refreshDesktopBackendPortFromSidecar();
        if (cancelled) return;
      }

      const ws = new WebSocket(buildExecWsUrl());
      wsRef.current = ws;
      let opened = false;
      let connectionClosed = false;

      if (idlePromptTimer !== null) {
        window.clearTimeout(idlePromptTimer);
      }
      idlePromptTimer = window.setTimeout(() => {
        nudgePromptIfIdle();
      }, 1200);

      ws.onopen = () => {
        if (cancelled) {
          ws.close();
          return;
        }

        opened = true;
        hasConnectedOnce = true;
        connectionAttempt = 0;
        disconnectedHintShownRef.current = false;
        xterm.writeln('\x1b[1;32m✓ Connected to pod shell\x1b[0m');
        xterm.writeln(`\x1b[1;36mPod:\x1b[0m ${namespace}/${podName}`);
        if (containerName) {
          xterm.writeln(`\x1b[1;36mContainer:\x1b[0m ${containerName}`);
        }
        xterm.writeln('');
        xterm.focus();

        // Ensure terminal is properly sized before sending dimensions
        doFit();
        setTimeout(() => {
          doFit();
          sendResize();
        }, 50);
        setTimeout(() => {
          doFit();
          sendResize();
        }, 150);

        // Prompt can be delayed on some shells/containers until first input.
        setTimeout(() => {
          nudgePromptIfIdle();
        }, 180);

        if (namespace === 'node') {
          setTimeout(() => {
            if (ws.readyState === WebSocket.OPEN) {
              ws.send('\n');
            }
          }, 180);
        }

        if (initialCommand && initialCommand.trim().length > 0) {
          setTimeout(() => {
            if (ws.readyState === WebSocket.OPEN) {
              ws.send(`${initialCommand.trim()}\n`);
            }
          }, 220);
        }
      };

      ws.onmessage = (event) => {
        if (typeof event.data === 'string') {
          if (event.data.length > 0) {
            sawShellOutput = true;
          }
          xterm.write(event.data);
        }
      };

      ws.onerror = (event) => {
        console.error('[Terminal] exec websocket error', {
          namespace,
          podName,
          containerName,
          url: buildExecWsUrl(),
          event,
        });
        if (!connectionClosed) {
          xterm.writeln('\x1b[1;31m✗ Connection error\x1b[0m');
        }
      };

      ws.onclose = (event) => {
        connectionClosed = true;
        if (!event.wasClean || !sawShellOutput) {
          console.error('[Terminal] exec websocket closed', {
            namespace,
            podName,
            containerName,
            code: event.code,
            reason: event.reason,
            wasClean: event.wasClean,
            sawShellOutput,
            url: buildExecWsUrl(),
          });
        }
        if (idlePromptTimer !== null) {
          window.clearTimeout(idlePromptTimer);
          idlePromptTimer = null;
        }
        if (wsRef.current === ws) {
          wsRef.current = null;
        }

        if (!cancelled && !opened && !hasConnectedOnce && connectionAttempt < 2) {
          connectionAttempt += 1;
          const retryDelayMs = connectionAttempt === 1 ? 250 : 700;
          xterm.writeln(`\r\n\x1b[90m[Reconnecting terminal (${connectionAttempt}/2)...]\x1b[0m`);
          reconnectTimer = window.setTimeout(() => {
            reconnectTimer = null;
            void connectSocket();
          }, retryDelayMs);
          return;
        }

        xterm.writeln('\r\n\x1b[90m[Session ended]\x1b[0m');
      };
    };

    void connectSocket();

    // Send terminal input directly to shell (pass-through mode)
    xterm.onData((data) => {
      const currentWs = wsRef.current;
      if (currentWs?.readyState === WebSocket.OPEN) {
        disconnectedHintShownRef.current = false;
        currentWs.send(data);
        return;
      }

      if (!disconnectedHintShownRef.current) {
        disconnectedHintShownRef.current = true;
        xterm.writeln('\r\n\x1b[90m[Shell disconnected — close this tab and open a new shell]\x1b[0m');
      }
    });

    const refocusTerminal = () => {
      if (!terminalRef.current || terminalRef.current.offsetWidth <= 0) return;
      doFit();
      sendResize();
      xterm.focus();
      nudgePromptIfIdle();
    };

    const handleFocus = () => {
      refocusTerminal();
    };

    const handlePointerDown = (event: PointerEvent) => {
      const container = terminalRef.current;
      if (!container || !container.contains(event.target as Node)) return;
      refocusTerminal();
    };

    const handlePanelTabActivated = () => {
      // Activation event fires after tab visibility/layout changes.
      window.setTimeout(refocusTerminal, 0);
      window.setTimeout(refocusTerminal, 50);
    };

    terminalRef.current.addEventListener('pointerdown', handleFocus);
    window.addEventListener('pointerdown', handlePointerDown, true);
    window.addEventListener('panel:tab-activated', handlePanelTabActivated);

    // Observe container size changes for responsive terminal
    const resizeObserver = new ResizeObserver((entries) => {
      // Only handle resize if container has valid dimensions
      const entry = entries[0];
      if (entry && entry.contentRect.width > 0) {
        handleResize();
      }
    });

    if (terminalRef.current) {
      resizeObserver.observe(terminalRef.current);
      // Immediate fit after observer attached
      doFit();
    }

    // Additional resize attempts to handle initial layout
    const layoutTimers = [
      window.setTimeout(() => {
        doFit();
        sendResize();
      }, 100),
      window.setTimeout(() => {
        doFit();
        sendResize();
      }, 200),
      window.setTimeout(() => {
        doFit();
        sendResize();
      }, 350),
      window.setTimeout(() => {
        doFit();
        sendResize();
      }, 500),
      // Additional fit for panels that may become visible later
      window.setTimeout(() => {
        doFit();
        sendResize();
      }, 1000),
    ];

    window.addEventListener('resize', handleResize);

    return () => {
      cancelled = true;
      if (stableWidthRafId !== null) {
        window.cancelAnimationFrame(stableWidthRafId);
      }
      if (resizeTimeoutRef.current) {
        window.clearTimeout(resizeTimeoutRef.current);
      }
      if (idlePromptTimer !== null) {
        window.clearTimeout(idlePromptTimer);
      }
      if (reconnectTimer !== null) {
        window.clearTimeout(reconnectTimer);
      }
      terminalRef.current?.removeEventListener('pointerdown', handleFocus);
      window.removeEventListener('pointerdown', handlePointerDown, true);
      window.removeEventListener('panel:tab-activated', handlePanelTabActivated);
      window.removeEventListener('resize', handleResize);
      resizeObserver.disconnect();
      layoutTimers.forEach((timer) => window.clearTimeout(timer));

      // Avoid browser warning: "WebSocket is closed before the connection is established".
      // Never call close() while CONNECTING; onopen handles cancelled instances.
      const currentWs = wsRef.current;
      if (currentWs?.readyState === WebSocket.OPEN || currentWs?.readyState === WebSocket.CLOSING) {
        currentWs.close();
      }
      wsRef.current = null;

      xterm.dispose();
    };
  // Only reconnect when connection params change, not when settings change
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [podName, namespace, containerName, initialCommand]);

  // Refit and restore keyboard focus when this terminal tab becomes visible again.
  useEffect(() => {
    if (!isActive) return;

    const xterm = xtermRef.current;
    const container = terminalRef.current;
    if (!xterm || !container) return;

    const refocus = () => {
      if (container.offsetWidth <= 0) return;
      try {
        fitAddonRef.current?.fit();
      } catch {
        // ignore fit errors during layout transitions
      }
      sendResize();
      xterm.focus();
    };

    const rafId = window.requestAnimationFrame(refocus);
    const timerId = window.setTimeout(refocus, 50);
    return () => {
      window.cancelAnimationFrame(rafId);
      window.clearTimeout(timerId);
    };
  }, [isActive]);

  // Update terminal theme/font when settings change (without reconnecting)
  useEffect(() => {
    const xterm = xtermRef.current;
    if (!xterm) return;

    const terminalThemeDark = settings.terminal.theme === 'auto'
      ? !!theme?.isDark
      : settings.terminal.theme === 'dark';
    
    const terminalPalette = settings.terminal.theme === 'auto'
      ? getAppThemeTerminalPalette(settings.generalThemePreset, terminalThemeDark ? 'dark' : 'light')
      : resolveTerminalThemePreset(settings.terminalThemePreset, terminalThemeDark ? 'dark' : 'light');
    
    const terminalFontFamily = toTerminalFontFamily(settings.terminal.fontName);

    xterm.options.theme = terminalPalette;
    xterm.options.fontSize = settings.terminal.fontSize;
    xterm.options.fontFamily = terminalFontFamily;

    // Force update xterm viewport background (xterm doesn't auto-update inline styles)
    const viewport = terminalRef.current?.querySelector('.xterm-viewport') as HTMLElement | null;
    if (viewport && terminalPalette.background) {
      viewport.style.backgroundColor = terminalPalette.background;
    }

    // Refit after font changes
    if (fitAddonRef.current) {
      try {
        fitAddonRef.current.fit();
      } catch (e) {
        // ignore
      }
    }
  }, [
    theme?.isDark,
    settings.terminal.fontName,
    settings.terminal.fontSize,
    settings.terminal.theme,
    settings.terminalThemePreset,
    settings.generalThemePreset,
  ]);

  // Resolve terminal background color based on theme mode
  const terminalBgMode = settings.terminal.theme === 'auto' 
    ? (theme?.isDark ? 'dark' : 'light') 
    : settings.terminal.theme;
  const terminalBgColor = settings.terminal.theme === 'auto'
    ? getAppThemeTerminalPalette(settings.generalThemePreset, terminalBgMode).background
    : resolveTerminalThemePreset(settings.terminalThemePreset, terminalBgMode).background;

  return (
    <div
      ref={terminalRef}
      className="terminal-container w-full h-full bg-surface-elevated rounded-md"
      tabIndex={-1}
      style={{ 
        background: terminalBgColor,
        minHeight: '200px',
        position: 'relative',
        overflow: 'hidden',
        boxSizing: 'border-box',
      }}
    />
  );
};
