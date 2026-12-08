interface CeramicSwitchProps {
  checked: boolean;
  disabled?: boolean;
  onToggle: (v: boolean) => void;
}

export function CeramicSwitch({ checked, disabled, onToggle }: CeramicSwitchProps) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      disabled={disabled}
      onClick={() => !disabled && onToggle(!checked)}
      className="relative w-[42px] h-[24px] rounded-full shrink-0 transition-all duration-200 cursor-pointer disabled:opacity-45 active:scale-95"
      style={{
        background: checked ? "var(--vermilion)" : "var(--switch-off)",
        boxShadow: checked
          ? "inset 0 1px 2px rgba(0,0,0,0.22), 0 0 0 1px var(--vermilion)"
          : "inset 0 1.5px 3px rgba(0,0,0,0.16), 0 0 0 1px var(--switch-off-border)",
      }}
    >
      <span
        className="block w-[18px] h-[18px] rounded-full bg-white transition-transform duration-250 ease-spring"
        style={{
          transform: checked ? "translateX(21px)" : "translateX(3px)",
          boxShadow:
            "0 1.5px 3.5px rgba(16, 14, 12, 0.28), 0 0.5px 1px rgba(16, 14, 12, 0.16), inset 0 1px 0 rgba(255, 255, 255, 0.95)",
        }}
      />
    </button>
  );
}
