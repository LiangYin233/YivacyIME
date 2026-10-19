export function Toast({ message, tone }: { message: string; tone: "success" | "error" }) {
  return (
    <div className={`toast toast-${tone}`} role={tone === "error" ? "alert" : "status"} aria-atomic="true">
      {message}
    </div>
  );
}
