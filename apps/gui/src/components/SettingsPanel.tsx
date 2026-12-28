import { Lock, RotateCcw } from "lucide-react";
import { memo } from "react";
import type { GuiSettings } from "../types";
import { NumberField, Segmented, SelectField, Switch } from "./Controls";

interface SettingsPanelProps {
  settings: GuiSettings;
  defaults: GuiSettings;
  defaultJobs: number;
  disabled: boolean;
  onChange: (patch: Partial<GuiSettings>) => void;
  onReset: () => void;
}

const QUALITY_PRESETS = [3, 4, 5, 6, 7].map((value) => ({
  value,
  label: value === 5 ? "5 · Standard" : String(value),
  title: value === 5 ? "Musepack quality 5 — default" : `Musepack quality ${value}`,
}));

export const SettingsPanel = memo(function SettingsPanel({
  settings,
  defaults,
  defaultJobs,
  disabled,
  onChange,
  onReset,
}: SettingsPanelProps) {
  const metadataDisabled = disabled;
  const artworkDisabled = metadataDisabled || !settings.writeTags;
  const loudnessDisabled = metadataDisabled || !settings.writeTags;
  const isDefault = JSON.stringify(settings) === JSON.stringify(defaults);

  return (
    <aside className="inspector" aria-label="Conversion settings">
      <div className="inspector-header">
        <h2>Settings</h2>
        {disabled ? (
          <span className="locked-pill">
            <Lock size={11} strokeWidth={2.2} aria-hidden="true" />
            Locked while converting
          </span>
        ) : null}
      </div>

      <div className="inspector-scroll">
        <section className="setting-section" aria-labelledby="settings-output">
          <h3 id="settings-output">Output</h3>
          <div className="field">
            <div className="field-label-row">
              <span className="field-label">Format</span>
              <span className="badge">.mpc</span>
            </div>
            <p className="hint">
              Musepack SV8 audio with a trailing APEv2 tag. One output format, matching the
              mpc-convert CLI.
            </p>
          </div>
        </section>

        <section className="setting-section" aria-labelledby="settings-quality">
          <h3 id="settings-quality">Quality</h3>
          <div className="field">
            <div className="field-label-row">
              <span className="field-label">Quality</span>
              <NumberField
                label="Musepack quality from 0 to 10"
                value={settings.quality}
                min={0}
                max={10}
                step={0.1}
                compact
                disabled={disabled}
                errorText="Use 0 to 10."
                onChange={(quality) => onChange({ quality })}
              />
            </div>
            <Segmented
              ariaLabel="Quality preset"
              value={Number.isInteger(settings.quality) ? settings.quality : -1}
              disabled={disabled}
              options={QUALITY_PRESETS}
              onChange={(quality) => onChange({ quality })}
              className="segmented-five"
            />
            <p className="hint">
              Musepack quality 5 is the default (standard). Fractional values from 0.0 to 10.0
              are accepted; higher values spend more bits.
            </p>
          </div>
        </section>

        <section className="setting-section" aria-labelledby="settings-metadata">
          <h3 id="settings-metadata">Metadata &amp; artwork</h3>
          <div className="field">
            <div className="switch-row">
              <div>
                <div className="field-label">Write metadata tags</div>
                <div className="hint">APEv2 title, artist, album, track, loudness, and more.</div>
              </div>
              <Switch
                label="Write metadata tags"
                checked={settings.writeTags}
                disabled={metadataDisabled}
                onChange={(writeTags) => onChange({ writeTags })}
              />
            </div>
            <div className="field-stack">
              <div className="switch-row">
                <div>
                  <div className="field-label">True-peak ReplayGain</div>
                  <div className="hint">
                    {settings.writeTags
                      ? "Use 4×-oversampled true peaks for peak tags and clipping protection. Slower; sample peaks are the default."
                      : "Turn on metadata tags to use ReplayGain peak analysis."}
                  </div>
                </div>
                <Switch
                  label="True-peak ReplayGain"
                  checked={settings.truePeak}
                  disabled={loudnessDisabled}
                  onChange={(truePeak) => onChange({ truePeak })}
                />
              </div>
            </div>
            <div className="field-stack">
              <div className="field-label-row">
                <span className="field-label">Cover art</span>
              </div>
              <Segmented
                ariaLabel="Cover art handling"
                value={settings.coverArt}
                disabled={artworkDisabled}
                options={[
                  { value: "embedded", label: "Embedded" },
                  { value: "external", label: "External" },
                  { value: "both", label: "Both" },
                ]}
                onChange={(coverArt) => onChange({ coverArt })}
                className="segmented-three"
              />
              <p className="hint">
                {!settings.writeTags
                  ? "Turn on metadata tags to use cover art."
                  : settings.coverArt === "embedded"
                    ? "Embed selected artwork as the APEv2 front-cover item (default)."
                    : settings.coverArt === "external"
                      ? "Write cover.jpg, cover.png, or cover.webp beside the audio instead of embedding."
                      : "Embed the same selected artwork and write it beside the audio."}
              </p>
            </div>
          </div>
        </section>

        <section className="setting-section" aria-labelledby="settings-signal">
          <h3 id="settings-signal">Sample handling</h3>
          <div className="field">
            <div className="field-label-row">
              <span className="field-label">Dither</span>
              <Segmented
                ariaLabel="Dither policy"
                value={settings.dither}
                disabled={disabled}
                options={[
                  { value: "tpdf", label: "TPDF" },
                  { value: "none", label: "None" },
                ]}
                onChange={(dither) => onChange({ dither })}
                className="segmented-inline"
              />
            </div>
            <p className="hint">
              {settings.dither === "tpdf"
                ? "TPDF is the default for 32-bit float and resampled samples. Integer PCM keeps its native precision."
                : "Plain truncation for 32-bit float and resampled samples."}
            </p>

            <div className="field-label-row field-gap">
              <label className="field-label" htmlFor="resample-select">
                Resample audio
              </label>
              <SelectField
                ariaLabel="Resampling policy"
                value={settings.resample}
                disabled={disabled}
                options={[
                  { value: "auto", label: "Auto (default)" },
                  { value: "off", label: "Off" },
                  { value: "32000", label: "32 kHz" },
                  { value: "37800", label: "37.8 kHz" },
                  { value: "44100", label: "44.1 kHz" },
                  { value: "48000", label: "48 kHz" },
                ]}
                onChange={(resample) => onChange({ resample })}
              />
            </div>
            <p className="hint">
              {settings.resample === "off"
                ? "Off rejects rates outside Musepack's native 32, 37.8, 44.1, and 48 kHz."
                : settings.resample === "auto"
                  ? "Auto keeps native rates untouched and maps Hi-Res rates to 44.1 or 48 kHz."
                  : `Convert every source not already at ${(Number(settings.resample) / 1000).toFixed(1).replace(/\.0$/, "")} kHz.`}
            </p>
          </div>
        </section>

        <section className="setting-section" aria-labelledby="settings-batch">
          <h3 id="settings-batch">Batch</h3>
          <div className="field">
            <div className="switch-row">
              <div>
                <div className="field-label">Include subfolders</div>
                <div className="hint">Descend into folders added to the queue.</div>
              </div>
              <Switch
                label="Include subfolders"
                checked={settings.recursive}
                disabled={disabled}
                onChange={(recursive) => onChange({ recursive })}
              />
            </div>
            <div className="switch-row">
              <div>
                <div className="field-label">Skip existing outputs</div>
                <div className="hint">Skip files instead of stopping on an existing destination.</div>
              </div>
              <Switch
                label="Skip existing outputs"
                checked={settings.skipExisting}
                disabled={disabled}
                onChange={(skipExisting) => onChange({ skipExisting })}
              />
            </div>
            <div className="field-stack">
              <div className="field-label-row">
                <span className="field-label">Parallel conversions</span>
                <Segmented
                  ariaLabel="Parallel conversion mode"
                  value={settings.jobsMode}
                  disabled={disabled}
                  options={[
                    { value: "auto", label: "Auto" },
                    { value: "custom", label: "Custom" },
                  ]}
                  onChange={(jobsMode) => onChange({ jobsMode })}
                  className="segmented-inline"
                />
              </div>
              {settings.jobsMode === "custom" ? (
                <div className="jobs-custom-row">
                  <span className="hint">Worker count</span>
                  <NumberField
                    label="Conversion worker count"
                    value={settings.jobs}
                    min={1}
                    integer
                    suffix="workers"
                    compact
                    disabled={disabled}
                    errorText="Use 1 or more."
                    onChange={(jobs) => onChange({ jobs })}
                  />
                </div>
              ) : (
                <p className="hint">
                  Uses all {defaultJobs} logical {defaultJobs === 1 ? "CPU" : "CPUs"}.
                </p>
              )}
            </div>
          </div>
        </section>
      </div>

      <div className="inspector-footer">
        <button
          type="button"
          className="btn btn-ghost reset-button"
          disabled={disabled || isDefault}
          onClick={onReset}
          title="Restore the CLI conversion defaults"
        >
          <RotateCcw size={14} strokeWidth={2} aria-hidden="true" />
          Reset to Defaults
        </button>
      </div>
    </aside>
  );
});
