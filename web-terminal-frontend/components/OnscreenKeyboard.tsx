'use client';

import { useState, useCallback, useRef, useEffect } from 'react';

interface OnscreenKeyboardProps {
  onInput: (data: string) => void;
  isVisible: boolean;
  onToggleVisibility: () => void;
  showControls?: boolean;
  onToggleControls?: () => void;
  /** Resize the shared pane to this screen (the only resize a phone sends). */
  onFitPane?: () => void;
  fontSize?: number;
  onFontSizeChange?: (delta: number) => void;
  minFontSize?: number;
  maxFontSize?: number;
}

import {
  CTRL_SHORTCUTS,
  ESCAPE_SEQUENCES,
  FUNCTION_ROW,
  MODIFIER_ROW,
  NAV_ROW,
  SYMBOL_ROW,
  getCtrlCode,
} from '@/lib/keyboard-layouts';
import type { KeyDefinition } from '@/lib/keyboard-layouts';
import { armModifiers, withModifiers } from '@/lib/armed-modifiers';
import { useStoredMacros, type Macro } from '@/lib/use-stored-macros';
import { MacroEditor } from '@/components/MacroEditor';
import { MacroList } from '@/components/MacroList';

const MACRO_LINE_DELAY_MS = 200;
// Split on it, the odd entries are the delays in seconds.
const MACRO_DELAY = /\[\[delay:([\d.]+)\]\]/i;

// A key acts on pointerdown (once per press, mouse or touch). Cancelling the
// mousedown that follows keeps the focus where it is, so the device's own
// keyboard does not open.
const keepFocus = (e: React.MouseEvent): void => e.preventDefault();


export function OnscreenKeyboard({
  onInput,
  isVisible,
  onToggleVisibility,
  showControls,
  onToggleControls,
  onFitPane,
  fontSize,
  onFontSizeChange,
  minFontSize = 8,
  maxFontSize = 32,
}: OnscreenKeyboardProps) {
  const [ctrlActive, setCtrlActive] = useState(false);
  const [altActive, setAltActive] = useState(false);
  const [shiftActive, setShiftActive] = useState(false);
  const [showFunctionKeys, setShowFunctionKeys] = useState(false);
  const [showMacros, setShowMacros] = useState(false);
  const { macros, saveMacros, saveError } = useStoredMacros();
  const [showMacroEditor, setShowMacroEditor] = useState(false);
  const [editingMacro, setEditingMacro] = useState<Macro | null>(null);
  const [macroName, setMacroName] = useState('');
  const [macroScript, setMacroScript] = useState('');
  const [macroSendEnter, setMacroSendEnter] = useState(true);
  const [playingMacro, setPlayingMacro] = useState<string | null>(null);
  // The playing macro's number; a run stops as soon as it no longer matches.
  const macroRunRef = useRef(0);

  // Replace the key templates of a piece of a macro line
  const processMacroText = useCallback((piece: string): string => {
    let text = piece;

    // Replace [[enter]] with carriage return
    text = text.replace(/\[\[enter\]\]/gi, '\r');

    // Replace [[shift+enter]] with carriage return (same as enter in most terminals)
    text = text.replace(/\[\[shift\+enter\]\]/gi, '\r');

    // Replace [[shift+tab]] with reverse tab (backtab)
    text = text.replace(/\[\[shift\+tab\]\]/gi, '\x1b[Z');

    // Replace [[tab]] with tab character
    text = text.replace(/\[\[tab\]\]/gi, '\t');

    // Replace [[esc]] or [[escape]] with escape character
    text = text.replace(/\[\[esc(?:ape)?\]\]/gi, '\x1b');

    // Replace [[ctrl+shift+X]] or [[shift+ctrl+X]] with control character (same as ctrl+X in most terminals)
    text = text.replace(/\[\[(?:ctrl\+shift|shift\+ctrl)\+([a-z])\]\]/gi, (_, char) => {
      return String.fromCharCode(char.toUpperCase().charCodeAt(0) - 64);
    });

    // Replace [[ctrl+X]] with control character
    text = text.replace(/\[\[ctrl\+([a-z])\]\]/gi, (_, char) => {
      return String.fromCharCode(char.toUpperCase().charCodeAt(0) - 64);
    });

    // Replace [[shift+X]] with uppercase character
    text = text.replace(/\[\[shift\+([a-z])\]\]/gi, (_, char) => {
      return char.toUpperCase();
    });

    // Replace [[space]] with space
    text = text.replace(/\[\[space\]\]/gi, ' ');

    return text;
  }, []);

  // Play a macro with delay between lines
  const playMacro = useCallback(async (macro: Macro) => {
    if (playingMacro) return; // Already playing

    const shouldSendEnter = macro.sendEnter !== false; // Default to true

    // For quick insert (no enter), just send immediately
    if (!shouldSendEnter) {
      const withoutDelays = (line: string) => line.split(MACRO_DELAY).filter((_, i) => i % 2 === 0).join('');
      onInput(macro.script.split('\n').map(line => processMacroText(withoutDelays(line))).join('\n'));
      return;
    }

    const run = ++macroRunRef.current;
    const stopped = () => macroRunRef.current !== run;
    setPlayingMacro(macro.id);

    const lines = macro.script.split('\n').filter(line => line.length > 0);

    for (let i = 0; i < lines.length; i++) {
      if (stopped()) break;

      const line = lines[i];

      // Send the text between the delays, and wait out each in turn
      let sentText = false;
      for (const [part, piece] of line.split(MACRO_DELAY).entries()) {
        if (part % 2 === 1) {
          await new Promise(resolve => setTimeout(resolve, parseFloat(piece) * 1000));
          if (stopped()) break;
          continue;
        }
        const text = processMacroText(piece);
        if (text) {
          onInput(text);
          sentText = true;
        }
      }
      if (stopped()) break;

      // Skip empty lines after template processing
      if (!sentText) continue;

      // Wait before sending enter
      await new Promise(resolve => setTimeout(resolve, MACRO_LINE_DELAY_MS));

      if (stopped()) break;

      // Send enter key
      onInput('\r');

      // Wait before next line (if not last line)
      if (i < lines.length - 1) {
        await new Promise(resolve => setTimeout(resolve, MACRO_LINE_DELAY_MS));
      }
    }

    if (!stopped()) setPlayingMacro(null);
  }, [playingMacro, onInput, processMacroText]);

  // Stop macro playback
  const stopMacro = useCallback(() => {
    macroRunRef.current += 1;
    setPlayingMacro(null);
  }, []);

  // Save or update a macro
  const saveMacro = useCallback(() => {
    if (!macroName.trim() || !macroScript.trim()) return;

    if (editingMacro) {
      // Update existing macro
      const changed = { ...editingMacro, name: macroName.trim(), script: macroScript, sendEnter: macroSendEnter };
      const saved = saveMacros(current =>
        current.some(m => m.id === changed.id)
          ? current.map(m => (m.id === changed.id ? changed : m))
          : [...current, changed]
      );
      if (!saved) return; // keep the editor, and what was typed, open
    } else {
      // Create new macro
      const newMacro: Macro = {
        id: Date.now().toString(),
        name: macroName.trim(),
        script: macroScript,
        sendEnter: macroSendEnter,
      };
      if (!saveMacros(current => [...current, newMacro])) return;
    }

    // Reset editor state
    setShowMacroEditor(false);
    setEditingMacro(null);
    setMacroName('');
    setMacroSendEnter(true);
    setMacroScript('');
  }, [macroName, macroScript, macroSendEnter, editingMacro, saveMacros]);

  // Delete a macro
  const deleteMacro = useCallback((id: string) => {
    saveMacros(current => current.filter(m => m.id !== id));
    if (editingMacro?.id === id) {
      setShowMacroEditor(false);
      setEditingMacro(null);
      setMacroName('');
      setMacroScript('');
    }
  }, [editingMacro, saveMacros]);

  // Open macro editor for editing
  const editMacro = useCallback((macro: Macro) => {
    setEditingMacro(macro);
    setMacroName(macro.name);
    setMacroScript(macro.script);
    setMacroSendEnter(macro.sendEnter !== false);
    setShowMacroEditor(true);
  }, []);

  // Open macro editor for new macro
  const newMacro = useCallback(() => {
    setEditingMacro(null);
    setMacroName('');
    setMacroScript('');
    setMacroSendEnter(true);
    setShowMacroEditor(true);
  }, []);

  // Send a key twice with a delay between
  const sendDoubleKey = useCallback((code: string, delayMs: number = 20) => {
    onInput(code);
    setTimeout(() => {
      onInput(code);
    }, delayMs);
  }, [onInput]);

  // Reset modifiers after a key press (except when sticky mode could be added)
  const resetModifiers = useCallback(() => {
    setCtrlActive(false);
    setAltActive(false);
    setShiftActive(false);
  }, []);

  useEffect(() => {
    armModifiers({ ctrl: ctrlActive, alt: altActive, shift: shiftActive }, resetModifiers);
    return () => armModifiers({ ctrl: false, alt: false, shift: false }, resetModifiers);
  }, [ctrlActive, altActive, shiftActive, resetModifiers]);

  const handleKeyPress = useCallback((key: KeyDefinition) => {
    if (key.isModifier) {
      // Toggle modifier state
      switch (key.modifierType) {
        case 'ctrl':
          setCtrlActive(prev => !prev);
          break;
        case 'alt':
          setAltActive(prev => !prev);
          break;
        case 'shift':
          setShiftActive(prev => !prev);
          break;
      }
      return;
    }

    onInput(withModifiers(key.code, { ctrl: ctrlActive, alt: altActive, shift: shiftActive }));
    resetModifiers();
  }, [ctrlActive, altActive, shiftActive, onInput, resetModifiers]);

  // Handle touch/click with haptic feedback if available
  const handleInteraction = useCallback((key: KeyDefinition, e: React.PointerEvent) => {
    e.preventDefault();
    e.stopPropagation();

    // Haptic feedback on supported devices
    if ('vibrate' in navigator) {
      navigator.vibrate(10);
    }

    handleKeyPress(key);
  }, [handleKeyPress]);

  const renderKey = (key: KeyDefinition, index: number) => {
    const isActive = (key.modifierType === 'ctrl' && ctrlActive) ||
                    (key.modifierType === 'alt' && altActive) ||
                    (key.modifierType === 'shift' && shiftActive);

    const widthClass = key.width === 1.5 ? 'min-w-[3rem] sm:min-w-[3.5rem]' : 'min-w-[2rem] sm:min-w-[2.5rem]';

    return (
      <button
        key={`${key.label}-${index}`}
        tabIndex={-1}
        className={`
          ${widthClass} h-9 sm:h-10 px-1.5 sm:px-2
          rounded-md text-xs sm:text-sm font-medium
          select-none touch-manipulation
          transition-all duration-100 active:scale-95
          ${isActive
            ? 'bg-blue-600/80 text-white border-blue-400/50 shadow-[0_0_10px_rgba(59,130,246,0.5)]'
            : 'bg-[#252525]/90 text-[#e0e0e0] border-[#3a3a3a]/50 hover:bg-[#353535]/90 active:bg-[#454545]/90'
          }
          border backdrop-blur-sm
        `}
        onPointerDown={(e) => handleInteraction(key, e)}
        onMouseDown={keepFocus}
        type="button"
      >
        <span className="hidden sm:inline">{key.label}</span>
        <span className="sm:hidden">{key.shortLabel || key.label}</span>
      </button>
    );
  };

  const renderArrowKeys = () => (
    <div className="flex flex-col items-center gap-0.5">
      <button
        tabIndex={-1}
        className="w-10 h-[30px] sm:w-12 sm:h-[34px] rounded-md text-sm font-medium
          select-none touch-manipulation transition-all duration-100 active:scale-95
          bg-[#252525]/90 text-[#e0e0e0] border border-[#3a3a3a]/50
          hover:bg-[#353535]/90 active:bg-[#454545]/90 backdrop-blur-sm"
        onPointerDown={(e) => handleInteraction({ label: '▲', code: ESCAPE_SEQUENCES.arrowUp }, e)}
        onMouseDown={keepFocus}
        type="button"
      >
        ▲
      </button>
      <div className="flex gap-0.5">
        <button
          tabIndex={-1}
          className="w-10 h-[30px] sm:w-12 sm:h-[34px] rounded-md text-sm font-medium
            select-none touch-manipulation transition-all duration-100 active:scale-95
            bg-[#252525]/90 text-[#e0e0e0] border border-[#3a3a3a]/50
            hover:bg-[#353535]/90 active:bg-[#454545]/90 backdrop-blur-sm"
          onPointerDown={(e) => handleInteraction({ label: '◀', code: ESCAPE_SEQUENCES.arrowLeft }, e)}
          onMouseDown={keepFocus}
          type="button"
        >
          ◀
        </button>
        <button
          tabIndex={-1}
          className="w-10 h-[30px] sm:w-12 sm:h-[34px] rounded-md text-sm font-medium
            select-none touch-manipulation transition-all duration-100 active:scale-95
            bg-[#252525]/90 text-[#e0e0e0] border border-[#3a3a3a]/50
            hover:bg-[#353535]/90 active:bg-[#454545]/90 backdrop-blur-sm"
          onPointerDown={(e) => handleInteraction({ label: '▼', code: ESCAPE_SEQUENCES.arrowDown }, e)}
          onMouseDown={keepFocus}
          type="button"
        >
          ▼
        </button>
        <button
          tabIndex={-1}
          className="w-10 h-[30px] sm:w-12 sm:h-[34px] rounded-md text-sm font-medium
            select-none touch-manipulation transition-all duration-100 active:scale-95
            bg-[#252525]/90 text-[#e0e0e0] border border-[#3a3a3a]/50
            hover:bg-[#353535]/90 active:bg-[#454545]/90 backdrop-blur-sm"
          onPointerDown={(e) => handleInteraction({ label: '▶', code: ESCAPE_SEQUENCES.arrowRight }, e)}
          onMouseDown={keepFocus}
          type="button"
        >
          ▶
        </button>
      </div>
    </div>
  );

  const renderCtrlShortcuts = () => (
    <div className="flex flex-wrap gap-1 justify-center">
      {CTRL_SHORTCUTS.map((key, index) => (
        <button
          key={`ctrl-${key.label}-${index}`}
          tabIndex={-1}
          className="min-w-[2.5rem] sm:min-w-[3rem] h-8 sm:h-9 px-2
            rounded-md text-xs sm:text-sm font-medium
            select-none touch-manipulation transition-all duration-100 active:scale-95
            bg-[#252525]/90 text-[#e0e0e0] border border-[#3a3a3a]/50
            hover:bg-[#353535]/90 active:bg-[#454545]/90 backdrop-blur-sm"
          onPointerDown={(e) => {
            e.preventDefault();
            e.stopPropagation();
            if ('vibrate' in navigator) navigator.vibrate(10);
            onInput(getCtrlCode(key.code));
          }}
          onMouseDown={keepFocus}
          type="button"
          title={key.tooltip}
        >
          <span className="text-blue-400 text-[10px] sm:text-xs">^</span>{key.label}
        </button>
      ))}
      {/* Double Ctrl+C button */}
      <button
        key="ctrl-cc"
        tabIndex={-1}
        className="min-w-[2.5rem] sm:min-w-[3rem] h-8 sm:h-9 px-2
          rounded-md text-xs sm:text-sm font-medium
          select-none touch-manipulation transition-all duration-100 active:scale-95
          bg-[#252525]/90 text-[#e0e0e0] border border-red-500/50
          hover:bg-[#353535]/90 active:bg-[#454545]/90 backdrop-blur-sm"
        onPointerDown={(e) => {
          e.preventDefault();
          e.stopPropagation();
          if ('vibrate' in navigator) navigator.vibrate(10);
          sendDoubleKey(getCtrlCode('c'), 20);
        }}
        onMouseDown={keepFocus}
        type="button"
        title="Send Ctrl+C twice with 20ms delay"
      >
        <span className="text-red-400 text-[10px] sm:text-xs">^</span>c<span className="text-red-400 text-[10px] sm:text-xs">^</span>c
      </button>
      {/* Double Ctrl+D button */}
      <button
        key="ctrl-dd"
        tabIndex={-1}
        className="min-w-[2.5rem] sm:min-w-[3rem] h-8 sm:h-9 px-2
          rounded-md text-xs sm:text-sm font-medium
          select-none touch-manipulation transition-all duration-100 active:scale-95
          bg-[#252525]/90 text-[#e0e0e0] border border-orange-500/50
          hover:bg-[#353535]/90 active:bg-[#454545]/90 backdrop-blur-sm"
        onPointerDown={(e) => {
          e.preventDefault();
          e.stopPropagation();
          if ('vibrate' in navigator) navigator.vibrate(10);
          sendDoubleKey(getCtrlCode('d'), 20);
        }}
        onMouseDown={keepFocus}
        type="button"
        title="Send Ctrl+D twice with 20ms delay"
      >
        <span className="text-orange-400 text-[10px] sm:text-xs">^</span>d<span className="text-orange-400 text-[10px] sm:text-xs">^</span>d
      </button>
    </div>
  );

  if (!isVisible) {
    return (
      <button
        onClick={onToggleVisibility}
        tabIndex={-1}
        className="fixed bottom-2 right-[71px] z-50 p-2 rounded-full
          bg-[#252525]/95 border border-[#3a3a3a]/50
          backdrop-blur-md shadow-lg hover:bg-[#353535]/95
          transition-all duration-200 hover:scale-105
          touch-manipulation select-none"
        style={{ color: 'var(--terminal-primary, #ff9500)' }}
        title="Show keyboard"
      >
        <svg xmlns="http://www.w3.org/2000/svg" className="w-6 h-6" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
          <rect x="2" y="4" width="20" height="16" rx="2" ry="2"/>
          <line x1="6" y1="8" x2="6" y2="8"/>
          <line x1="10" y1="8" x2="10" y2="8"/>
          <line x1="14" y1="8" x2="14" y2="8"/>
          <line x1="18" y1="8" x2="18" y2="8"/>
          <line x1="6" y1="12" x2="6" y2="12"/>
          <line x1="10" y1="12" x2="10" y2="12"/>
          <line x1="14" y1="12" x2="14" y2="12"/>
          <line x1="18" y1="12" x2="18" y2="12"/>
          <line x1="7" y1="16" x2="17" y2="16"/>
        </svg>
      </button>
    );
  }

  return (
    <div
      className="fixed bottom-0 left-0 right-0 z-50
        bg-[#1a1a1a]/95 backdrop-blur-xl
        border-t border-[#2a2a2a]/80
        shadow-[0_-4px_30px_rgba(0,0,0,0.5)]
        transition-transform duration-300 ease-out
        select-none
        max-h-[50vh] lg:max-h-none flex flex-col"
      // Prevent native keyboard from appearing when tapping the on-screen keyboard
      onTouchStart={(e) => {
        // Stop propagation to prevent terminal input from getting focus
        e.stopPropagation();
      }}
    >
      {saveError && (
        <div role="alert" className="px-2 py-1 text-xs text-white bg-red-700">
          Macro not saved: {saveError}
        </div>
      )}
      {/* Header with mode toggles and close button */}
      <div className="flex items-center justify-between px-2 py-1.5 border-b border-[#2a2a2a]/50">
        <div className="flex gap-1">
          <button
            onClick={() => { setShowFunctionKeys(prev => !prev); setShowMacros(false); }}
            tabIndex={-1}
            className="px-2.5 py-1 rounded text-xs font-medium transition-colors"
            style={showFunctionKeys
              ? { backgroundColor: 'var(--terminal-primary, #ff9500)', color: 'white' }
              : { backgroundColor: 'rgba(42, 42, 42, 0.8)', color: '#a0a0a0' }
            }
          >
            F1-F12
          </button>
          <button
            onClick={() => { setShowMacros(prev => !prev); setShowFunctionKeys(false); }}
            tabIndex={-1}
            className="px-2.5 py-1 rounded text-xs font-medium transition-colors"
            style={showMacros
              ? { backgroundColor: 'var(--terminal-primary, #ff9500)', color: 'white' }
              : { backgroundColor: 'rgba(42, 42, 42, 0.8)', color: '#a0a0a0' }
            }
          >
            Macros
          </button>
        </div>

        {/* Center section: Modifier indicators and font size */}
        <div className="flex items-center gap-3">
          {/* Modifier indicators */}
          <div className="flex gap-1.5 text-[10px] sm:text-xs">
            {ctrlActive && <span className="px-1.5 py-0.5 rounded bg-blue-600/60 text-white">CTRL</span>}
            {altActive && <span className="px-1.5 py-0.5 rounded bg-purple-600/60 text-white">ALT</span>}
            {shiftActive && <span className="px-1.5 py-0.5 rounded bg-green-600/60 text-white">SHIFT</span>}
          </div>

          {/* Font size controls */}
          {fontSize !== undefined && onFontSizeChange && (
            <div className="flex items-center gap-0.5">
              <button
                onClick={() => onFontSizeChange(-1)}
                disabled={fontSize <= minFontSize}
                tabIndex={-1}
                className="p-1 rounded bg-[#2a2a2a]/80 hover:bg-[#3a3a3a]/80 disabled:opacity-30 disabled:cursor-not-allowed transition-colors"
                style={{ color: 'var(--terminal-primary, #ff9500)' }}
                title="Decrease font size"
              >
                <svg className="w-3.5 h-3.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M20 12H4" />
                </svg>
              </button>
              <span className="text-[10px] font-mono text-[#a0a0a0] min-w-[2rem] text-center" title="Font size">
                {fontSize}px
              </span>
              <button
                onClick={() => onFontSizeChange(1)}
                disabled={fontSize >= maxFontSize}
                tabIndex={-1}
                className="p-1 rounded bg-[#2a2a2a]/80 hover:bg-[#3a3a3a]/80 disabled:opacity-30 disabled:cursor-not-allowed transition-colors"
                style={{ color: 'var(--terminal-primary, #ff9500)' }}
                title="Increase font size"
              >
                <svg className="w-3.5 h-3.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M12 4v16m8-8H4" />
                </svg>
              </button>
            </div>
          )}
        </div>

        <div className="flex items-center gap-1">
          {/* Fit the shared pane to this screen */}
          {onFitPane && (
            <button
              onClick={onFitPane}
              tabIndex={-1}
              className="p-1.5 rounded-md transition-colors hover:bg-[#2a2a2a]/80"
              style={{ color: 'var(--terminal-primary, #ff9500)' }}
              title="Fit pane to this screen"
              aria-label="Fit pane to this screen"
            >
              <svg xmlns="http://www.w3.org/2000/svg" className="w-5 h-5" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                {/* Maximize/fit icon */}
                <polyline points="15 3 21 3 21 9"/>
                <polyline points="9 21 3 21 3 15"/>
                <line x1="21" y1="3" x2="14" y2="10"/>
                <line x1="3" y1="21" x2="10" y2="14"/>
              </svg>
            </button>
          )}

          {/* Header/Footer toggle button */}
          {onToggleControls && (
            <button
              onClick={onToggleControls}
              tabIndex={-1}
              className="p-1.5 rounded-md transition-colors hover:bg-[#2a2a2a]/80"
              style={{
                color: showControls
                  ? 'var(--terminal-primary, #ff9500)'
                  : '#808080'
              }}
              title={showControls ? 'Hide header/footer' : 'Show header/footer'}
            >
              <svg xmlns="http://www.w3.org/2000/svg" className="w-5 h-5" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                {/* Layout/panels icon */}
                <rect x="3" y="3" width="18" height="18" rx="2" ry="2"/>
                <line x1="3" y1="9" x2="21" y2="9"/>
                <line x1="3" y1="15" x2="21" y2="15"/>
              </svg>
            </button>
          )}

          {/* Close keyboard button */}
          <button
            onClick={onToggleVisibility}
            tabIndex={-1}
            className="p-1.5 rounded-md text-[#808080] hover:text-[#e0e0e0]
              hover:bg-[#2a2a2a]/80 transition-colors"
            title="Hide keyboard"
          >
            <svg xmlns="http://www.w3.org/2000/svg" className="w-5 h-5" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <line x1="18" y1="6" x2="6" y2="18"/>
              <line x1="6" y1="6" x2="18" y2="18"/>
            </svg>
          </button>
        </div>
      </div>

      {/* Keyboard content */}
      <div className="p-2 flex-1 overflow-y-auto">
        {/* Macros section (conditional) - takes full keyboard space */}
        {showMacros ? (
          <div className="space-y-3">
            {/* Macro Editor */}
            {showMacroEditor ? (
              <MacroEditor
                macroName={macroName}
                onMacroNameChange={setMacroName}
                macroScript={macroScript}
                onMacroScriptChange={setMacroScript}
                macroSendEnter={macroSendEnter}
                onMacroSendEnterChange={setMacroSendEnter}
                isEditing={editingMacro !== null}
                onCancel={() => {
                  setShowMacroEditor(false);
                  setEditingMacro(null);
                  setMacroName('');
                  setMacroScript('');
                  setMacroSendEnter(true);
                }}
                onSave={saveMacro}
              />
            ) : (
              <MacroList
                macros={macros}
                playingMacro={playingMacro}
                onPlay={playMacro}
                onStop={stopMacro}
                onEdit={editMacro}
                onDelete={deleteMacro}
                onNew={newMacro}
              />
            )}
          </div>
        ) : (
          <div className="max-h-[45vh] lg:max-h-none overflow-y-auto lg:overflow-visible">
            {/* Main keyboard section with symbols grid */}
            <div className="flex flex-col lg:flex-row gap-3 items-center lg:items-end justify-center">
              {/* Main keyboard controls */}
              <div className="space-y-2">
                {/* Function keys row (conditional) */}
                {showFunctionKeys && (
                  <div className="flex flex-wrap gap-1 justify-center pb-1 border-b border-[#2a2a2a]/30">
                    {FUNCTION_ROW.map(renderKey)}
                  </div>
                )}

                <div className="flex flex-col sm:flex-row gap-2 sm:gap-4 items-center justify-center">
                  {/* Navigation and modifiers */}
                  <div className="flex flex-col gap-0.5">
                    {/* Nav row */}
                    <div className="flex flex-wrap gap-1 justify-center">
                      {NAV_ROW.map(renderKey)}
                    </div>

                    {/* Modifier row */}
                    <div className="flex gap-1 justify-center">
                      {MODIFIER_ROW.map(renderKey)}
                    </div>
                  </div>

                  {/* Arrow keys */}
                  <div className="flex items-center">
                    {renderArrowKeys()}
                  </div>
                </div>

                {/* Ctrl shortcuts row */}
                <div className="pt-[3px] border-t border-[#2a2a2a]/30">
                  {renderCtrlShortcuts()}
                </div>
              </div>

              {/* Symbols grid - below on mobile, right side on lg+ */}
              <div className="flex flex-col">
                <div className="grid grid-cols-8 gap-0.5">
                  {SYMBOL_ROW.map((key, index) => (
                    <button
                      key={`sym-${key.label}-${index}`}
                      tabIndex={-1}
                      className="w-8 h-8 sm:w-9 sm:h-9 rounded text-xs sm:text-sm font-medium
                        select-none touch-manipulation transition-all duration-100 active:scale-95
                        bg-[#252525]/90 text-[#e0e0e0] border border-[#3a3a3a]/50
                        hover:bg-[#353535]/90 active:bg-[#454545]/90"
                      onPointerDown={(e) => {
                        e.preventDefault();
                        e.stopPropagation();
                        if ('vibrate' in navigator) navigator.vibrate(10);
                        handleKeyPress(key);
                      }}
                      onMouseDown={keepFocus}
                      type="button"
                    >
                      {key.label}
                    </button>
                  ))}
                </div>
              </div>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
