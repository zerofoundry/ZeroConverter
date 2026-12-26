import { useState } from "react";
import { useTranslation } from "react-i18next";
import { useThumbnail } from "../../application/thumbnailService";
import type { IconKind } from "../common/FileTypeIcon";
import { DetailsPanel } from "./DetailsPanel";
import { panelModel, type PanelIntent } from "./panelModel";
import { ImageViewer, type ViewerImage } from "./ImageViewer";

type Props = {
  model: Parameters<typeof panelModel>[0];
  name?: string;
  path?: string;
  images: ViewerImage[];
  kind: IconKind;
  icon?: { size: number; crop: boolean };
  onIntent: (intent: PanelIntent) => void;
};
export function PreviewPanel({ model, name, path, images, kind, icon, onIntent }: Props) {
  const { t } = useTranslation();
  const quick = useThumbnail(path);
  const sharp = useThumbnail(path, 512);
  const url = sharp || quick;
  const [viewer, setViewer] = useState<{ images: ViewerImage[]; start: number }>();
  const modules = panelModel({
    ...model,
    preview: name
      ? {
          id: "preview",
          url,
          name,
          kind,
          loading: !!path && url === undefined,
          label: t("inspector.preview") + " · " + name,
        }
      : undefined,
    icons:
      icon && url
        ? {
            id: "icons",
            url,
            crop: icon.crop,
            sizes: [16, 24, 32, 48].filter((n) => n <= icon.size),
            title: t("studio.iconPreview"),
          }
        : undefined,
  });
  return (
    <>
      <DetailsPanel
        title={t("inspector.title")}
        modules={modules}
        onIntent={(intent) => {
          if (intent !== "preview") return onIntent(intent);
          if (!path || !name) return;
          const start = images.findIndex((item) => item.path === path);
          setViewer(start < 0 ? { images: [{ name, path }], start: 0 } : { images, start });
        }}
      />
      {viewer && <ImageViewer {...viewer} onClose={() => setViewer(undefined)} />}
    </>
  );
}
