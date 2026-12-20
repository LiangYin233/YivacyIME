import { type CSSProperties, useId } from "react";
import { CALLIGRAPHY_STROKES, CALLIGRAPHY_VIEWBOX } from "./calligraphyPaths";

export function CalligraphyPhrase() {
  const uid = useId().replace(/:/g, "_");

  return (
    <div className="guide-calligraphy" role="img" aria-label="字在本地 拼的自在">
      <svg className="guide-calligraphy-svg" viewBox={CALLIGRAPHY_VIEWBOX} aria-hidden="true">
        <defs>
          {CALLIGRAPHY_STROKES.map((stroke) => {
            const clipDelay = stroke.delayMs + Math.round(stroke.durationMs * 0.14);
            const clipStyle = {
              animationDelay: `${clipDelay}ms`,
              animationDuration: `${stroke.revealMs}ms`,
            } as CSSProperties;

            return (
              <clipPath key={stroke.id} id={`${uid}-${stroke.id}`}>
                <rect
                  className={`guide-calligraphy-clip guide-calligraphy-clip-${stroke.axis}`}
                  x={stroke.x}
                  y={stroke.y}
                  width={stroke.width}
                  height={stroke.height}
                  style={clipStyle}
                />
              </clipPath>
            );
          })}
        </defs>

        {CALLIGRAPHY_STROKES.map((stroke) => {
          const outlineStyle = {
            animationDelay: `${stroke.delayMs}ms`,
            animationDuration: `${stroke.durationMs}ms`,
          } as CSSProperties;

          return (
            <g key={stroke.id}>
              <path
                className={stroke.emphasis ? "guide-calligraphy-fill is-brand" : "guide-calligraphy-fill"}
                d={stroke.d}
                fill="#1A241F"
                fillRule="nonzero"
                clipPath={`url(#${uid}-${stroke.id})`}
              />
              <path
                className="guide-calligraphy-outline"
                d={stroke.d}
                fill="none"
                stroke="#1A241F"
                strokeWidth={1.15}
                strokeLinecap="round"
                strokeLinejoin="round"
                pathLength={1}
                style={outlineStyle}
              />
            </g>
          );
        })}
      </svg>
    </div>
  );
}
