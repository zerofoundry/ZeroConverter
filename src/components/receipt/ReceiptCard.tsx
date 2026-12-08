import React, { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Check, CircleAlert, X } from "lucide-react";
import { receiptPage, type Receipt } from "../../application/notifications";

const ICON = {
  success: <Check size={19} strokeWidth={2} aria-hidden="true" />,
  warning: <CircleAlert size={18} strokeWidth={2} aria-hidden="true" />,
  failure: <X size={18} strokeWidth={2} aria-hidden="true" />,
};

/**
 * The desktop notification window's page (`#/receipt`): one card that the
 * Rust side fills, sizes to its content, shows in the screen corner, and hides again.
 * Hover pauses dismissal; clicking opens the Activity Log with the full text.
 */
export const ReceiptCard: React.FC = () => {
  const { t } = useTranslation();
  const [receipt, setReceipt] = useState<Receipt | null>(null);
  const headRef = useRef<HTMLDivElement>(null);
  const titleRef = useRef<HTMLParagraphElement>(null);
  const bodyRef = useRef<HTMLParagraphElement>(null);
  const hintRef = useRef<HTMLParagraphElement>(null);

  useEffect(() => {
    document.documentElement.classList.add("zc-receipt-page");
    receiptPage.current().then((r) => r && setReceipt(r)).catch(() => {});
    const off = receiptPage.onShow(setReceipt);
    return () => {
      off.then((stop) => stop()).catch(() => {});
    };
  }, []);

  // Measure the full natural height and tell Rust before the window appears.
  useLayoutEffect(() => {
    if (!receipt) return;
    requestAnimationFrame(() => {
      const headH = headRef.current?.offsetHeight ?? 16;
      const titleH = titleRef.current?.offsetHeight ?? 20;
      const bodyH = bodyRef.current?.scrollHeight ?? 20;
      const hintH = hintRef.current ? hintRef.current.offsetHeight + 8 : 0;
      // 28px vertical padding + 2px borders + 10px header bottom gap + 4px title/body gap
      const contentH = Math.max(29, titleH + 4 + bodyH + hintH);
      const totalH = Math.ceil(headH + 10 + contentH + 30);
      receiptPage.painted(totalH).catch(() => {});
    });
  }, [receipt]);

  if (!receipt) return null;
  const isIssue = receipt.tone === "warning" || receipt.tone === "failure";

  return (
    <div
      className={`zc-receipt zc-receipt--${receipt.tone}`}
      role="status"
      onClick={() => receiptPage.openLog().catch(() => {})}
      onMouseEnter={() => receiptPage.setHover(true).catch(() => {})}
      onMouseLeave={() => receiptPage.setHover(false).catch(() => {})}
    >
      <div ref={headRef} className="zc-receipt-head">
        <p className="zc-receipt-brand">ZeroConverter</p>
        <button
          type="button"
          className="zc-receipt-close"
          aria-label={t("receipt.dismiss")}
          title={t("receipt.dismiss")}
          onClick={(e) => {
            e.stopPropagation();
            receiptPage.dismiss().catch(() => {});
          }}
        >
          <X size={13} strokeWidth={1.75} aria-hidden="true" />
        </button>
      </div>
      <div className="zc-receipt-row">
        <span className="zc-receipt-icon">{ICON[receipt.tone]}</span>
        <div className="zc-receipt-content">
          <p ref={titleRef} className="zc-receipt-title" title={receipt.title}>
            {receipt.title}
          </p>
          <p ref={bodyRef} className="zc-receipt-body">
            {receipt.body}
          </p>
          {isIssue && (
            <p ref={hintRef} className="zc-receipt-hint">
              {t("receipt.clickForDetails")}
            </p>
          )}
        </div>
      </div>
    </div>
  );
};
