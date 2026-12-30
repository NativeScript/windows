using System;
using System.IO;
using System.Linq;
using System.Xml.Linq;

namespace NativeScript.Windows.ManifestMerger
{
    public sealed class AppxManifestMerger
    {
        public ManifestMergeResult MergeFiles(
            string? sourceManifest,
            string targetManifest,
            ManifestMergeOptions? options = null,
            ManifestOverrideOptions? overrideOptions = null)
        {
            if (string.IsNullOrWhiteSpace(targetManifest))
            {
                throw new ArgumentException("Target manifest path is required.", nameof(targetManifest));
            }

            var hasOverrides = overrideOptions?.HasAnyOverride == true;
            if (!hasOverrides && string.IsNullOrWhiteSpace(sourceManifest))
            {
                throw new ArgumentException("Source manifest path is required.", nameof(sourceManifest));
            }

            if (!File.Exists(targetManifest))
            {
                return new ManifestMergeResult(
                    ManifestMergeStatus.TargetMissing,
                    "No target manifest found: " + targetManifest,
                    new ManifestMergePlan());
            }

            var targetFullPath = ManifestXmlFile.ResolvePath(targetManifest);
            var targetDirectory = Path.GetDirectoryName(targetFullPath);
            var hasSourcePath = !string.IsNullOrWhiteSpace(sourceManifest);
            var resolvedSourcePath = hasSourcePath
                ? ManifestXmlFile.ResolvePath(sourceManifest!, targetDirectory)
                : string.Empty;

            var sourceExists = hasSourcePath && File.Exists(resolvedSourcePath);
            var isSameFile = hasSourcePath && ManifestXmlFile.AreSamePath(resolvedSourcePath, targetFullPath, targetDirectory);

            if (!hasOverrides)
            {
                if (!sourceExists)
                {
                    return new ManifestMergeResult(
                        ManifestMergeStatus.SourceMissing,
                        "No source manifest found: " + sourceManifest,
                        new ManifestMergePlan());
                }

                if (isSameFile)
                {
                    return new ManifestMergeResult(
                        ManifestMergeStatus.SameFile,
                        "Source and target manifest are the same file: " + targetManifest,
                        new ManifestMergePlan());
                }
            }

            // Load both manifests before mutating or writing so malformed source XML never leaves
            // the target partially modified on disk.
            var shouldMergeSource = sourceExists && !isSameFile;
            var sourceDoc = shouldMergeSource
                ? ManifestXmlFile.Load(resolvedSourcePath, LoadOptions.None).Document
                : null;
            var targetFile = ManifestXmlFile.Load(targetManifest);
            var target = targetFile.Document;

            var overrideUpdates = hasOverrides
                ? new AppxManifestOverrider().Apply(target, overrideOptions!)
                : 0;

            ManifestMergePlan plan;
            if (sourceDoc != null)
            {
                plan = Merge(sourceDoc, target, options);
            }
            else
            {
                plan = new ManifestMergePlan();
                ValidateIfRequested(target, options, plan);
            }

            if (plan.HasErrors)
            {
                return new ManifestMergeResult(
                    ManifestMergeStatus.ValidationFailed,
                    "Merged manifest into " + targetManifest + " was not saved because validation failed.",
                    plan);
            }

            if (overrideUpdates == 0 && !plan.HasMutations)
            {
                return new ManifestMergeResult(
                    ManifestMergeStatus.Unchanged,
                    "Manifest already up to date; skipped writing " + targetManifest,
                    FilterDiagnosticsForUnchanged(plan, hasOverrides));
            }

            if (!targetFile.WriteIfChanged(targetManifest, target))
            {
                return new ManifestMergeResult(
                    ManifestMergeStatus.Unchanged,
                    "Manifest already up to date; skipped writing " + targetManifest,
                    FilterDiagnosticsForUnchanged(plan, hasOverrides));
            }

            var message = sourceDoc != null
                ? "Merged manifest from " + sourceManifest + " into " + targetManifest
                : "Applied " + overrideUpdates + " manifest override(s) to " + targetManifest;

            return new ManifestMergeResult(
                ManifestMergeStatus.Merged,
                message,
                plan);
        }

        // When overrides + merge round-trip back to the exact bytes already on disk, suppress
        // transient MM001/MM002 churn diagnostics caused by the in-memory override step while
        // retaining any validation diagnostics.
        private static ManifestMergePlan FilterDiagnosticsForUnchanged(ManifestMergePlan plan, bool hadOverrides)
        {
            if (!hadOverrides || plan.Diagnostics.Count == 0)
            {
                return plan;
            }

            var filtered = new ManifestMergePlan();
            foreach (var diagnostic in plan.Diagnostics)
            {
                if (diagnostic.Code == ManifestDiagnosticCodes.Validation)
                {
                    filtered.AddDiagnostic(diagnostic.Severity, diagnostic.Code, diagnostic.Path, diagnostic.Message);
                }
            }

            return filtered;
        }

        public ManifestMergePlan Merge(XDocument source, XDocument target, ManifestMergeOptions? options = null)
        {
            ValidateDocuments(source, target);

            var plan = new ManifestMergePlan();
            MergeCore(source, target, plan, dryRun: false);
            ValidateIfRequested(target, options, plan);
            return plan;
        }

        public ManifestMergePlan PlanMerge(XDocument source, XDocument target, ManifestMergeOptions? options = null)
        {
            ValidateDocuments(source, target);

            var targetClone = new XDocument(target);
            var plan = new ManifestMergePlan();
            MergeCore(source, targetClone, plan, dryRun: false);
            ValidateIfRequested(targetClone, options, plan);
            return plan;
        }

        public ManifestMergePlan Diff(XDocument source, XDocument target, ManifestMergeOptions? options = null)
        {
            return PlanMerge(source, target, options);
        }

        public ManifestMergePlan DiffFiles(string sourceManifest, string targetManifest, ManifestMergeOptions? options = null)
        {
            if (string.IsNullOrWhiteSpace(sourceManifest))
            {
                throw new ArgumentException("Source manifest path is required.", nameof(sourceManifest));
            }

            if (string.IsNullOrWhiteSpace(targetManifest))
            {
                throw new ArgumentException("Target manifest path is required.", nameof(targetManifest));
            }

            var targetFullPath = ManifestXmlFile.ResolvePath(targetManifest);
            var resolvedSourcePath = ManifestXmlFile.ResolvePath(sourceManifest, Path.GetDirectoryName(targetFullPath));
            return Diff(
                ManifestXmlFile.Load(resolvedSourcePath, LoadOptions.None).Document,
                ManifestXmlFile.Load(targetManifest).Document,
                options);
        }

        private static void MergeCore(XDocument source, XDocument target, ManifestMergePlan plan, bool dryRun)
        {
            MergeVisualElements(source, target, plan, dryRun);
            MergeCapabilities(source, target, plan, dryRun);
            MergeTopLevelSections(source, target, plan, dryRun);
        }

        private static void MergeVisualElements(XDocument source, XDocument target, ManifestMergePlan plan, bool dryRun)
        {
            foreach (var sourceVisualElements in source.Descendants().Where(element => ManifestRuleSet.HasLocalName(element, "VisualElements")))
            {
                var targetApplication = ManifestRuleSet.FindApplicationForVisualElements(sourceVisualElements, target, plan);
                if (targetApplication == null)
                {
                    AddElement(target.Root!, sourceVisualElements, plan, dryRun);
                    continue;
                }

                MergeElementIntoParent(sourceVisualElements, targetApplication, plan, dryRun);
            }
        }

        private static void MergeCapabilities(XDocument source, XDocument target, ManifestMergePlan plan, bool dryRun)
        {
            foreach (var sourceCapabilities in source.Descendants().Where(element => ManifestRuleSet.HasLocalName(element, "Capabilities")))
            {
                var targetCapabilities = target.Root!.Elements()
                    .FirstOrDefault(element => ManifestRuleSet.HasLocalName(element, "Capabilities"));

                if (targetCapabilities == null)
                {
                    AddElement(target.Root, sourceCapabilities, plan, dryRun);
                    continue;
                }

                MergeCollectionChildren(sourceCapabilities, targetCapabilities, plan, dryRun);
            }
        }

        private static void MergeTopLevelSections(XDocument source, XDocument target, ManifestMergePlan plan, bool dryRun)
        {
            foreach (var sourceTopLevel in source.Root!.Elements())
            {
                if (ManifestRuleSet.IsExcludedTopLevelSection(sourceTopLevel))
                {
                    continue;
                }

                var targetTopLevel = ManifestRuleSet.FindTargetMatch(sourceTopLevel, target.Root!, plan);
                if (targetTopLevel == null)
                {
                    AddElement(target.Root!, sourceTopLevel, plan, dryRun);
                    continue;
                }

                MergeElement(sourceTopLevel, targetTopLevel, plan, dryRun);
            }
        }

        private static void MergeElementIntoParent(XElement sourceElement, XElement targetParent, ManifestMergePlan plan, bool dryRun)
        {
            var targetElement = ManifestRuleSet.FindTargetMatch(sourceElement, targetParent, plan);
            if (targetElement == null)
            {
                AddElement(targetParent, sourceElement, plan, dryRun);
                return;
            }

            MergeElement(sourceElement, targetElement, plan, dryRun);
        }

        private static void MergeElement(XElement sourceElement, XElement targetElement, ManifestMergePlan plan, bool dryRun)
        {
            if (XNode.DeepEquals(sourceElement, targetElement))
            {
                plan.AddChange(
                    ManifestChangeKind.SkipEquivalent,
                    ManifestPaths.GetPath(targetElement),
                    "Skipped equivalent element.");
                return;
            }

            plan.AddChange(
                ManifestChangeKind.MergeElement,
                ManifestPaths.GetPath(targetElement),
                "Merged source element into matching target element.");

            plan.AddDiagnostic(
                ManifestDiagnosticSeverity.Warning,
                ManifestDiagnosticCodes.ElementCollision,
                ManifestPaths.GetPath(targetElement),
                "Source and target elements share a manifest identity but are not equivalent.");

            foreach (var attribute in sourceElement.Attributes())
            {
                MergeAttribute(targetElement, attribute, plan, dryRun);
            }

            foreach (var sourceChild in sourceElement.Elements())
            {
                MergeElementIntoParent(sourceChild, targetElement, plan, dryRun);
            }
        }

        private static void MergeCollectionChildren(XElement sourceSection, XElement targetSection, ManifestMergePlan plan, bool dryRun)
        {
            foreach (var sourceChild in sourceSection.Elements())
            {
                MergeElementIntoParent(sourceChild, targetSection, plan, dryRun);
            }
        }

        private static void MergeAttribute(XElement targetElement, XAttribute sourceAttribute, ManifestMergePlan plan, bool dryRun)
        {
            var targetAttribute = targetElement.Attribute(sourceAttribute.Name);
            var path = ManifestPaths.GetAttributePath(targetElement, sourceAttribute);

            if (targetAttribute == null)
            {
                plan.AddChange(ManifestChangeKind.AddAttribute, path, "Added source attribute.");
                if (!dryRun)
                {
                    targetElement.SetAttributeValue(sourceAttribute.Name, sourceAttribute.Value);
                }

                return;
            }

            if (targetAttribute.Value == sourceAttribute.Value)
            {
                return;
            }

            plan.AddChange(ManifestChangeKind.ReplaceAttribute, path, "Replaced target attribute value.");
            plan.AddDiagnostic(
                ManifestDiagnosticSeverity.Warning,
                ManifestDiagnosticCodes.AttributeOverwrite,
                path,
                "Attribute value changed from '" + targetAttribute.Value + "' to '" + sourceAttribute.Value + "'.");

            if (!dryRun)
            {
                targetAttribute.Value = sourceAttribute.Value;
            }
        }

        private static void AddElement(XElement targetParent, XElement sourceElement, ManifestMergePlan plan, bool dryRun)
        {
            var targetPath = ManifestPaths.GetPath(targetParent) + "/" + sourceElement.Name.LocalName;
            plan.AddChange(
                ManifestChangeKind.AddElement,
                targetPath,
                "Added source element.");

            if (!dryRun)
            {
                targetParent.Add(new XElement(sourceElement));
            }
        }

        private static void ValidateIfRequested(XDocument target, ManifestMergeOptions? options, ManifestMergePlan plan)
        {
            if (options?.ValidateMergedManifest != true)
            {
                return;
            }

            foreach (var diagnostic in new AppxManifestValidator().Validate(target, options))
            {
                plan.AddDiagnostic(diagnostic.Severity, diagnostic.Code, diagnostic.Path, diagnostic.Message);
            }
        }

        private static void ValidateDocuments(XDocument source, XDocument target)
        {
            if (source == null)
            {
                throw new ArgumentNullException(nameof(source));
            }

            if (target == null)
            {
                throw new ArgumentNullException(nameof(target));
            }

            if (source.Root == null)
            {
                throw new InvalidOperationException("Source manifest has no root element.");
            }

            if (target.Root == null)
            {
                throw new InvalidOperationException("Target manifest has no root element.");
            }
        }
    }
}
