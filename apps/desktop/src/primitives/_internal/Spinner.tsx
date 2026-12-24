import { Loader } from "lucide-react";
import styles from "./Spinner.module.css";

export interface SpinnerProps {
  size?: number;
}

/** Decorative loading indicator. The busy state is conveyed by aria-busy on
 *  the owning control, so the spinner itself is hidden from assistive tech. */
export function Spinner({ size = 14 }: SpinnerProps) {
  return <Loader className={styles.spin} size={size} aria-hidden="true" focusable="false" />;
}
