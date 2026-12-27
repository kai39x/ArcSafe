use crate::locale::Language;

pub fn translate(language: Language, en: &str) -> &str {
    if !matches!(language, Language::Spanish | Language::French) {
        return en;
    }
    let (es, fr) = match en {
        "Extract" => ("Extraer", "Extraire"),
        "Manage archives" => ("Gestionar archivos", "Gérer les archives"),
        "Pack" => ("Comprimir", "Compresser"),
        "Queue" => ("Cola", "File d’attente"),
        "Recovery" => ("Recuperación", "Récupération"),
        "Integrity check" => ("Verificar integridad", "Vérifier l’intégrité"),
        "Salvage" => ("Rescatar archivos", "Sauvetage"),
        "Settings" => ("Configuración", "Paramètres"),
        "Archive tools" => ("Herramientas", "Outils d’archive"),
        "Workspace" => ("Espacio de trabajo", "Espace de travail"),
        "Local workspace" => ("Espacio de trabajo local", "Espace de travail local"),
        "Free" => ("Libre", "Libre"),
        "Extract archive" => ("Extraer archivo", "Extraire une archive"),
        "New extraction" => ("Nueva extracción", "Nouvelle extraction"),
        "Source archive" => ("Archivo de origen", "Archive source"),
        "Drop one or more archives here" => (
            "Suelta aquí uno o más archivos comprimidos",
            "Déposez une ou plusieurs archives ici",
        ),
        "Browse…" => ("Examinar…", "Parcourir…"),
        "Output folder" => ("Carpeta de destino", "Dossier de destination"),
        "Output" => ("Destino", "Destination"),
        "File conflicts" => ("Conflictos de archivos", "Conflits de fichiers"),
        "Stop on conflict" => ("Detener si hay conflictos", "Arrêter en cas de conflit"),
        "Use a new folder" => ("Usar otra carpeta", "Utiliser un nouveau dossier"),
        "Replace after confirmation" => {
            ("Reemplazar tras confirmar", "Remplacer après confirmation")
        }
        "Skip existing files" => (
            "Omitir archivos existentes",
            "Ignorer les fichiers existants",
        ),
        "Keep both" => ("Conservar ambos", "Conserver les deux"),
        "Choose where to create the new output folder." => (
            "Elige dónde crear la carpeta de destino.",
            "Choisissez où créer le dossier de destination.",
        ),
        "Choose an existing output folder." => (
            "Elige una carpeta de destino existente.",
            "Choisissez un dossier de destination existant.",
        ),
        "Extraction mode" => ("Modo de extracción", "Mode d’extraction"),
        "Keep the original and select files." => (
            "Conserva el original y elige los archivos.",
            "Conservez l’original et choisissez les fichiers.",
        ),
        "Free disk space and delete the archive with your approval." => (
            "Libera espacio y elimina el original con tu permiso.",
            "Libère de l’espace et supprime l’archive avec votre accord.",
        ),
        "Recommend a mode based on space." => (
            "Sugiere un modo según el espacio libre.",
            "Suggère un mode selon l’espace libre.",
        ),
        "Password, source checksum and journal" => (
            "Contraseña, suma de verificación y registro",
            "Mot de passe, somme de contrôle et journal",
        ),
        "Check archive and disk space" => (
            "Comprobar archivo y espacio",
            "Vérifier l’archive et l’espace",
        ),
        "Preview contents" => ("Ver contenido", "Aperçu du contenu"),
        "Extract here (keep archive)" => (
            "Extraer aquí y conservar el original",
            "Extraire ici et garder l’archive",
        ),
        "Edit options" => ("Editar opciones", "Modifier les options"),
        "Archive" => ("Archivo comprimido", "Archive"),
        "Archive parts" => ("Partes del archivo", "Parties de l’archive"),
        "Parts in one archive" => ("Partes de un archivo", "Parties d’une archive"),
        "Preflight" => ("Comprobación previa", "Vérification préalable"),
        "Destination" => ("Destino", "Destination"),
        "Entries" => ("Elementos", "Éléments"),
        "Archive size" => ("Tamaño del archivo", "Taille de l’archive"),
        "Output size" => ("Tamaño extraído", "Taille après extraction"),
        "Free space at check" => ("Espacio libre inicial", "Espace libre initial"),
        "Estimated peak extra space" => (
            "Espacio adicional máximo estimado",
            "Pic d’espace supplémentaire estimé",
        ),
        "Estimated disk space recovered" => ("Espacio que se liberará", "Espace à libérer estimé"),
        "Space shortfall" => ("Espacio que falta", "Espace manquant"),
        "Source filesystem" => (
            "Sistema de archivos de origen",
            "Système de fichiers source",
        ),
        "Output filesystem" => (
            "Sistema de archivos de destino",
            "Système de fichiers cible",
        ),
        "Maximum file size" => ("Tamaño máximo de archivo", "Taille maximale par fichier"),
        "Space simulator" => ("Simulador de espacio", "Simulation de l’espace"),
        "Max-Space report" => ("Informe de Max-Space", "Rapport Max-Space"),
        "Advanced settings" => ("Configuración avanzada", "Paramètres avancés"),
        "Advanced options" => ("Opciones avanzadas", "Options avancées"),
        "Preferences" => ("Preferencias", "Préférences"),
        "Language" => ("Idioma", "Langue"),
        "Appearance" => ("Apariencia", "Apparence"),
        "Light" => ("Claro", "Clair"),
        "Default extraction mode" => (
            "Modo de extracción predeterminado",
            "Mode d’extraction par défaut",
        ),
        "Max-Space always asks before changing the archive." => (
            "Max-Space siempre pide permiso antes de modificar el archivo.",
            "Max-Space demande toujours votre accord avant de modifier l’archive.",
        ),
        "Minimum free space" => ("Espacio libre mínimo", "Espace libre minimal"),
        "If output paths already exist" => {
            ("Si el destino ya existe", "Si la destination existe déjà")
        }
        "Replace" => ("Reemplazar", "Remplacer"),
        "Skip" => ("Omitir", "Ignorer"),
        "Stop" => ("Detener", "Arrêter"),
        "Close progress details when extraction succeeds" => (
            "Ocultar el progreso al completar la extracción",
            "Masquer la progression une fois l’extraction réussie",
        ),
        "Save preferences" => ("Guardar preferencias", "Enregistrer les préférences"),
        "Preferences saved" => ("Preferencias guardadas", "Préférences enregistrées"),
        "Automatically check GitHub for updates at startup" => (
            "Buscar actualizaciones en GitHub al iniciar",
            "Rechercher les mises à jour sur GitHub au démarrage",
        ),
        "Could not check for updates" => (
            "No se pudieron buscar actualizaciones",
            "Échec de la recherche de mises à jour",
        ),
        "Dismiss" => ("Cerrar", "Fermer"),
        "Release notes" => ("Notas de la versión", "Notes de version"),
        "Download and launch MSI installer" => (
            "Descargar y ejecutar el instalador MSI",
            "Télécharger et lancer le programme d’installation MSI",
        ),
        "Archive contents" => ("Contenido del archivo", "Contenu de l’archive"),
        "Open archive" => ("Abrir archivo", "Ouvrir l’archive"),
        "Open output folder" => (
            "Abrir carpeta de destino",
            "Ouvrir le dossier de destination",
        ),
        "Extract selected" => ("Extraer selección", "Extraire la sélection"),
        "Select all" => ("Seleccionar todo", "Tout sélectionner"),
        "Clear selection" => ("Borrar selección", "Désélectionner tout"),
        "Search files and folders" => (
            "Buscar archivos y carpetas",
            "Rechercher des fichiers et dossiers",
        ),
        "Choose one or more archives" => (
            "Elige uno o más archivos comprimidos",
            "Choisissez une ou plusieurs archives",
        ),
        "Choose an archive" => ("Elige un archivo comprimido", "Choisissez une archive"),
        "Choose where to create the output folder" => (
            "Elige dónde crear la carpeta de destino",
            "Choisissez où créer le dossier de destination",
        ),
        "Choose an output folder" => (
            "Elige una carpeta de destino",
            "Choisissez un dossier de destination",
        ),
        "Choose a checksum file" => (
            "Elige un archivo de sumas de verificación",
            "Choisissez un fichier de sommes de contrôle",
        ),
        "All files" => ("Todos los archivos", "Tous les fichiers"),
        "Password" => ("Contraseña", "Mot de passe"),
        "Password (optional)" => ("Contraseña (opcional)", "Mot de passe (facultatif)"),
        "Archive password (optional)" => (
            "Contraseña del archivo (opcional)",
            "Mot de passe de l’archive (facultatif)",
        ),
        "Confirm password" => ("Confirmar contraseña", "Confirmer le mot de passe"),
        "Use saved password" => (
            "Usar contraseña guardada",
            "Utiliser le mot de passe enregistré",
        ),
        "Forget saved password" => (
            "Eliminar contraseña guardada",
            "Effacer le mot de passe enregistré",
        ),
        "Save password after success" => (
            "Guardar contraseña si la operación tiene éxito",
            "Enregistrer le mot de passe en cas de réussite",
        ),
        "Journal" => ("Registro", "Journal"),
        "Journal (optional)" => ("Registro (opcional)", "Journal (facultatif)"),
        "Open journal" => ("Abrir registro", "Ouvrir le journal"),
        "Resume extraction" => ("Reanudar extracción", "Reprendre l’extraction"),
        "Resume" => ("Reanudar", "Reprendre"),
        "Cancel" => ("Cancelar", "Annuler"),
        "Cancel safely" => ("Cancelar con seguridad", "Annuler en toute sécurité"),
        "Pause" => ("Pausar", "Suspendre"),
        "Continue" => ("Continuar", "Continuer"),
        "Technical details" => ("Detalles técnicos", "Détails techniques"),
        "Extraction complete" => ("Extracción completada", "Extraction terminée"),
        "Extracting…" => ("Extrayendo…", "Extraction en cours…"),
        "Reading archive contents…" => ("Leyendo el contenido…", "Lecture de l’archive…"),
        "Reading archive metadata and checking free space…" => (
            "Comprobando el archivo y el espacio…",
            "Vérification de l’archive et de l’espace…",
        ),
        "Verifying archive checksums…" => (
            "Verificando sumas de comprobación…",
            "Vérification des sommes de contrôle…",
        ),
        "Verifying extracted files before deleting the archive…" => (
            "Verificando los archivos extraídos antes de borrar el original…",
            "Vérification des fichiers extraits avant suppression de l’archive…",
        ),
        "Validating the source and journal…" => (
            "Validando el origen y el registro…",
            "Validation de la source et du journal…",
        ),
        "Waiting for disk space…" => ("Esperando espacio libre…", "En attente d’espace libre…"),
        "Max-Space permanently releases data from the original archive. If this is your only copy, the original archive cannot be recovered." => {
            (
                "Max-Space elimina datos del archivo de forma permanente. Si es tu única copia, no podrás recuperar el original.",
                "Max-Space supprime définitivement des données de l’archive. Si c’est votre seule copie, vous ne pourrez pas récupérer l’original.",
            )
        }
        "I agree to free disk space during extraction and permanently delete the archive and any remaining parts after verification" => {
            (
                "Acepto liberar espacio durante la extracción y eliminar definitivamente el archivo y las partes restantes tras la verificación.",
                "J’accepte de libérer de l’espace pendant l’extraction et de supprimer définitivement l’archive et les parties restantes après vérification.",
            )
        }
        "Eligible parts are deleted when the extraction no longer needs them and records the space released. The first part is deleted after final verification." => {
            (
                "Las partes se eliminan cuando dejan de ser necesarias y se registra el espacio liberado. La primera se elimina tras la verificación final.",
                "Les parties devenues inutiles sont supprimées après enregistrement de l’espace libéré. La première est supprimée après vérification finale.",
            )
        }
        "Output verified. The original archive and its parts were deleted." => (
            "Datos extraídos verificados. Se eliminaron el archivo original y sus partes.",
            "Fichiers extraits vérifiés. L’archive originale et ses parties ont été supprimées.",
        ),
        "I agree to replace the existing files identified during the check" => (
            "Acepto reemplazar los archivos existentes identificados durante la comprobación.",
            "J’accepte de remplacer les fichiers existants identifiés lors de la vérification.",
        ),
        "Activity log" => ("Registro de actividad", "Journal d’activité"),
        "Verified and saved" => ("Verificado y guardado", "Vérifié et enregistré"),
        "Check integrity" => ("Verificar integridad", "Vérifier l’intégrité"),
        "Healthy" => ("Íntegro", "Intact"),
        "Corrupt" => ("Dañado", "Endommagé"),
        "Could not verify" => ("Verificación fallida", "Vérification impossible"),
        "Scan for recoverable files" => (
            "Buscar archivos recuperables",
            "Rechercher les fichiers récupérables",
        ),
        "Recover verified files" => (
            "Recuperar archivos verificados",
            "Récupérer les fichiers vérifiés",
        ),
        "Verified" => ("Verificado", "Vérifié"),
        "Folder" => ("Carpeta", "Dossier"),
        "File" => ("Archivo", "Fichier"),
        "Contents" => ("Contenido", "Contenu"),
        "Name" => ("Nombre", "Nom"),
        "Size" => ("Tamaño", "Taille"),
        "Date" => ("Fecha", "Date"),
        "Format" => ("Formato", "Format"),
        "Archive path" => ("Ruta del archivo", "Chemin de l’archive"),
        "Compression level" => ("Nivel de compresión", "Niveau de compression"),
        "Create archive" => ("Crear archivo", "Créer l’archive"),
        "Source files and folders" => (
            "Archivos y carpetas de origen",
            "Fichiers et dossiers sources",
        ),
        "Add files…" => ("Añadir archivos…", "Ajouter des fichiers…"),
        "Add folder…" => ("Añadir carpeta…", "Ajouter un dossier…"),
        "Remove" => ("Quitar", "Retirer"),
        "Add archives…" => ("Añadir archivos comprimidos…", "Ajouter des archives…"),
        "Run queue" => ("Iniciar cola", "Démarrer la file"),
        "Pause queue" => ("Pausar cola", "Suspendre la file"),
        "Waiting" => ("En espera", "En attente"),
        "Running" => ("En curso", "En cours"),
        "Paused" => ("En pausa", "En pause"),
        "Complete" => ("Completado", "Terminé"),
        "Failed" => ("Error", "Échec"),
        "Add to queue" => ("Añadir a la cola", "Ajouter à la file"),
        "Find unfinished jobs" => (
            "Buscar tareas pendientes",
            "Rechercher les tâches inachevées",
        ),
        "Scan folder" => ("Examinar carpeta", "Analyser le dossier"),
        "Recovery diagnostics" => ("Diagnóstico de recuperación", "Diagnostic de récupération"),
        "Export report" => ("Exportar informe", "Exporter le rapport"),
        "Unavailable" => ("No disponible", "Indisponible"),
        _ => return en,
    };
    if language == Language::Spanish {
        es
    } else {
        fr
    }
}
