export function Toast({ message, tone }: { message: string; tone: "success" | "error" }) {
  return <div className={`toast toast-${tone}`}>{message}</div>;
}
